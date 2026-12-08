//! The present desk: a thread that owns one swap chain and absorbs every
//! wait the display makes on it.
//!
//! The physics, measured on a live rig: a panel's frames arrive on the
//! *host's* UI thread, and any wait the chain makes is a wait that
//! thread pays — wgpu serialises a whole device, so a wait taken by
//! another thread's `present` arrives as *this* thread's `submit` all
//! the same (4.7 ms of a 5.3 ms frame, once). A host wants no part of
//! that: its messages, menus and other plugins would sit behind a
//! plugin's GPU wait. A frost app that owns its window can afford the
//! wait — for it the blocking present *is* the loop's clock — so the
//! desk is for guests only: the engine draws into the offscreen target
//! it already builds, submits, and is done; what it used to do last,
//! acquire a back buffer and present into it, it now *posts*.
//!
//! The desk's chain is configured by its own law, stated in the
//! configure below and nowhere negotiable: never wait for the blank,
//! never throttle the poster. Unthrottled, the posted bursts answer at
//! once and the device lock is held for the microsecond of a real
//! submission; where a driver nonetheless extracts a wait — a
//! compositor admitting at its own rate is the one the measurements
//! name — it belongs to this thread alone, whose entire purpose is the
//! chain. Carrying the frame over is one fullscreen blit, the same
//! pipeline the stretch pass has always used. The posted payload is all `Send + Sync`
//! (`RenderPipeline`, `BindGroup`); only the chain itself lives on the
//! desk side, and it never comes back.
//!
//! Three rules keep the arrangement honest:
//!
//! - *Latest wins.* A panel paints faster than the display admits; the
//!   desk takes the newest frame posted since its last pass and lets the
//!   superseded ones die unposted. A queue that delivered every frame
//!   would only show ever-older pictures while the wait did the sorting.
//! - *The chain speaks only on its thread.* Configure, acquire, present,
//!   suboptimal, lost: all desk-side. The frame side asks for a resize
//!   or a fresh surface by posting, and reads [`Desk::surface_lost`]
//!   for the answer — the same question the host asks today.
//! - *The desk waits; nothing it waits on matters.* Its thread has no
//!   messages, no timers, and no obligations beyond presenting what the
//!   frame side last finished — so whatever the chain still asks of it
//!   (a reconfigure's wait for idle, a driver that paces anyway) has
//!   nowhere else to leak to.
//! - *The device goes quiet for a rebuild.* `Surface::configure` waits
//!   for the queue to drain, and wgpu's DX12 backend turns a submission
//!   that lands during that wait into a validation error — a panic at
//!   the default sink, on this thread, which would kill the presenter.
//!   So a rebuild stamps a brief stand-down on the shared clock, the
//!   frame side answers it by dropping the beat instead of submitting
//!   one, and the stamp's expiry makes the promise self-healing: a desk
//!   that dies mid-rebuild starves no painter forever.
//!
//! The desk is opt-in per surface. A frost app that owns its window keeps
//! its inline present — its wait is its clock, and an experiment must
//! earn its keep before it replaces a working one.

// On the web there is no other half of the desk to build — `start` says
// no — so everything the thread would have consumed (its messages, the
// inbox, the chain loop, the quiesce stamp's clock) reads as never used.
// That is the platform's shape, not rot: the frame-side half still
// compiles, which is what keeps `app.rs`'s desk seams type-checked there.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::channel;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;

use super::app::{SurfaceRecovery, surface_failure};
use super::windowing::prefer_srgb_format;
use wgpu::{
    BindGroup, CommandEncoderDescriptor, CurrentSurfaceTexture, Device, LoadOp, PresentMode, Queue,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline, StoreOp, Surface,
};

/// The surface carried to the desk thread.
///
/// `wgpu::Surface` refuses to be `Send` because a window handle is a
/// thread-affine thing *to Windows* — messages belong to their thread.
/// A Vulkan surface's chain calls are not: create, configure, acquire
/// and present take no thread affinity on this platform, and this one
/// is created on the frame thread but configured, acquired, presented,
/// reconfigured and dropped exclusively here. When the native surface
/// is lost, the frame side builds a replacement over the same window
/// (only it holds the platform handle) and posts it through the same
/// door; the old one is still only ever touched here.
pub(crate) struct SurfaceSend(pub Surface<'static>);

// SAFETY: see the type's comment — every call on the wrapped surface
// happens on the desk thread, from construction of this value's move
// onward, and no reference to it survives elsewhere. The web target
// carries no such move: the desk thread exists on native targets only
// (see `Desk::start`), where the device behind a surface is an `Rc`
// the browser's main thread owns outright. The impl stands on the web
// because the channel's message type names it and `send` asks for
// `Send`; no desk — and so no message, and no move — can exist there.
unsafe impl Send for SurfaceSend {}

/// One finished frame, posted for the display.
///
/// The scene is submitted when this is built: what travels is the pair
/// the blit pass needs — the stretch pipeline and the bind group whose
/// sampler reads the frame's offscreen target — plus the frame's extent,
/// which the desk matches its chain to.
pub(crate) struct DeskFrame {
    pub pipeline: RenderPipeline,
    pub bind_group: BindGroup,
    pub width: u32,
    pub height: u32,
}

/// What the desk's chain is configured with beyond what the surface
/// itself declares: the adapter the surface's default configuration
/// must be asked of, and the format the host pinned when it built its
/// surface. Format, alpha and colour space are the surface's own facts
/// — the desk starts from its answer, exactly as the inline path does,
/// and holds no opinions of its own about them. The present mode and
/// queue depth are the desk's own choice, from what the surface offers,
/// by a law the frame side does not get to set: a hosted panel may
/// never be made to wait for a display it does not own.
pub(crate) struct DeskConfig {
    pub adapter: wgpu::Adapter,
    /// The surface format the host chose when it built its surface,
    /// honoured exactly as the inline path honours it — kept while the
    /// surface offers it, the sRGB twin when not — because panel and
    /// compositor have to agree on what the pixels mean.
    pub host_format: Option<wgpu::TextureFormat>,
}

/// A message from the frame thread to the desk.
enum DeskMsg {
    /// A finished frame; posting a newer one retires the older unseen.
    Frame(DeskFrame),
    /// The surface's extent changed; the chain follows before the next
    /// frame is taken. `0` on either axis parks the desk: there is no
    /// such thing as a one-pixel-wide swap chain to present to.
    Resize { width: u32, height: u32 },
    /// The native surface was lost and the frame side built a
    /// replacement; the desk adopts it and configures it at the size
    /// it last knew.
    Recreate(SurfaceSend),
    /// The desk stops, and drops the surface it owns. Its own drop
    /// sends this; an explicit call is the same message earlier.
    Stop,
}

/// What the inbox holds between passes: each slot only ever keeps the
/// newest thing posted to it, which is the whole coalescing law. Kept
/// apart from the wgpu calls so the sorting is testable without a
/// display — or a driver that blocks.
#[derive(Default)]
struct Inbox {
    frame: Option<DeskFrame>,
    resize: Option<Option<(u32, u32)>>,
    recreate: Option<SurfaceSend>,
    stop: bool,
}

impl Inbox {
    /// Take everything the channel holds *without waiting*, newest wins.
    /// The first `recv` of the pass is the wake-up; this is the part that
    /// decides which of everything that happened while the desk blocked
    /// is worth a frame.
    fn drain(&mut self, rx: &Receiver<DeskMsg>) {
        while let Ok(msg) = rx.try_recv() {
            self.merge(msg);
        }
    }

    fn merge(&mut self, msg: DeskMsg) {
        match msg {
            DeskMsg::Frame(frame) => self.frame = Some(frame),
            DeskMsg::Resize { width, height } => self.resize = Some(Some((width, height))),
            DeskMsg::Recreate(surface) => {
                self.recreate = Some(surface);
                // A fresh surface wants the chain it has not been given
                // yet, whatever the resize slot says.
                self.resize = Some(None);
            }
            DeskMsg::Stop => self.stop = true,
        }
    }
}

/// The frame side's end of a present desk. Owns the thread: dropping it
/// stops the desk, joins it, and lets the surface it owned drop on the
/// desk's own thread before the device behind it goes away.
pub(crate) struct Desk {
    tx: Option<Sender<DeskMsg>>,
    join: Option<JoinHandle<()>>,
    /// Set when acquire says the native surface is gone — the same
    /// question the inline chain answers with `Frost::surface_lost`
    /// today, answered now by the only thread that can know. The frame
    /// side reads it after its frame and starts the host's rebuild
    /// dance, same as before.
    lost: Arc<AtomicBool>,
    /// The quiesce stamp: an expiry instant (millis since the epoch)
    /// during which the frame side must not submit, because the desk is
    /// rebuilding the chain. `Surface::configure` waits for the device
    /// to go quiet, and wgpu's DX12 backend answers a submission that
    /// lands during that wait with a validation error — raised by
    /// default as a panic on the desk's own thread. The desk shares one
    /// device with the frame side, and the frame side submits every
    /// beat, so a reconfigure racing a live stream is the rule, not the
    /// exception — every first-open storm is one. The stamp is an
    /// expiry rather than a flag so the protocol is self-healing: if
    /// this thread dies for any reason, the frame side resumes on its
    /// own after the expiry and no panel is starved by a dead promise.
    quiesce: Arc<AtomicU64>,
}

/// Whether a quiesce stamp currently holds: set, unexpired. Pure, so
/// the self-healing law is testable without a display.
fn quiesce_active(stamp_ms: u64, now_ms: u64) -> bool {
    stamp_ms != 0 && now_ms < stamp_ms
}

/// Millis since the epoch, the clock both ends of the quiesce stamp read.
fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How long a quiesce stamp stays credible: long enough to outlast a
/// chain rebuild (buffer frees and creates answer in milliseconds),
/// short enough that a desk which dies mid-rebuild starves nobody for
/// more than a blink.
const QUIESCE_MS: u64 = 250;

impl Desk {
    /// Start the desk over `surface`, configured at `width`x`height` (zero
    /// parks it until the first [`Desk::resize`] says otherwise). The
    /// `device` and `queue` are clones; the frame side keeps its own and
    /// submits scene work beside the desk's blits — a `wgpu::Queue`
    /// serialises submissions between threads itself, which is what lets
    /// the two ends keep one device.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn start(
        device: Device,
        queue: Queue,
        surface: Surface<'static>,
        size: (u32, u32),
        config: DeskConfig,
    ) -> Self {
        let (tx, rx) = channel();
        let lost = Arc::new(AtomicBool::new(false));
        let lost_thread = Arc::clone(&lost);
        let quiesce = Arc::new(AtomicU64::new(0));
        let quiesce_thread = Arc::clone(&quiesce);
        let join = std::thread::Builder::new()
            .name("frost-present".into())
            .spawn(move || {
                run(
                    rx,
                    device,
                    queue,
                    SurfaceSend(surface),
                    size,
                    config,
                    lost_thread,
                    quiesce_thread,
                )
            })
            .expect("spawn frost-present");
        Desk {
            tx: Some(tx),
            join: Some(join),
            lost,
            quiesce,
        }
    }

    /// The web target has no desk to start: the desk *is* a thread — the
    /// one that owns the chain and pays every wait the display makes —
    /// and the web backend's device is an `Rc` the browser's main thread
    /// owns outright, which no wrapper may honestly promise across one.
    /// Nothing on the web can ask: a desk belongs to an embedded guest,
    /// and a guest lives inside a native host's window. This arm exists
    /// so the web target keeps type-checking the desk's seams in
    /// `app.rs`, where the desire for a desk is a runtime flag rather
    /// than a platform; reaching this call at runtime would mean the
    /// arrangement changed, and says so loudly rather than parking a
    /// surface nobody will ever acquire.
    #[cfg(target_arch = "wasm32")]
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

    /// Whether the frame side must not submit right now, because the
    /// desk is rebuilding the chain and wgpu requires a quiet device
    /// while it does. A frame answered by skipping is the cost: one
    /// missed beat per chain rebuild, against a panic where a race
    /// lost it before.
    pub(crate) fn quiesced(&self) -> bool {
        quiesce_active(self.quiesce.load(Ordering::Acquire), epoch_ms())
    }

    /// Post a finished frame. Never blocks: the channel is unbounded and
    /// the inbox keeps only the newest frame anyway, so the queue holds
    /// at most one frame that matters.
    pub(crate) fn frame(&self, frame: DeskFrame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DeskMsg::Frame(frame));
        }
    }

    /// The surface's extent changed. The desk applies the newest posting
    /// before its next frame, so the frame side may resize mid-burst —
    /// a drag posts a size per step and the chain rebuilds once, for the
    /// frame that finally gets drawn.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DeskMsg::Resize { width, height });
        }
    }

    /// Hand the desk a rebuilt native surface after a loss.
    pub(crate) fn recreate(&self, surface: Surface<'static>) {
        self.lost.store(false, Ordering::Relaxed);
        if let Some(tx) = &self.tx {
            let _ = tx.send(DeskMsg::Recreate(SurfaceSend(surface)));
        }
    }

    /// Whether acquire last said the native surface is gone. The frame
    /// side asks after its frame, exactly as it asks the inline chain.
    pub(crate) fn surface_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        // Whatever the thread was last promising the frame side, this
        // desk is gone; take the promise back rather than let the
        // expiry stand as a reason to drop frames until it lapses.
        self.quiesce.store(0, Ordering::Release);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(DeskMsg::Stop);
        }
        // Joining is the contract: the desk dropped the surface on its
        // own thread, so by the time this returns nothing of the device
        // behind the chain is still in use by it.
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// The desk thread: wait for work, sort it, carry the newest frame to
/// the display, and hold whatever the display makes it wait for —
/// here, on the thread whose whole purpose is the chain, and nowhere
/// that drew a frame.
// The parameter list is the thread's whole world handed over at spawn:
// the channel, the shared device and queue, the chain it owns, the size
// and law it starts with, and the two words the frame side reads back.
// A struct around them would rename nothing that matters.
#[allow(clippy::too_many_arguments)]
fn run(
    rx: Receiver<DeskMsg>,
    device: Device,
    queue: Queue,
    mut surface: SurfaceSend,
    mut size: (u32, u32),
    config: DeskConfig,
    lost: Arc<AtomicBool>,
    quiesce: Arc<AtomicU64>,
) {
    let mut inbox = Inbox::default();
    // Whether the chain is configured and may be asked for a texture.
    // A desk starts unconfigured like every chain frost owns: asking an
    // unconfigured one is a wgpu panic, and a panic is not something a
    // plugin may hand to any thread.
    let mut configured = false;
    loop {
        // The wake-up. Blocking here is the desk's idle: a panel nobody
        // paints needs no present clock of its own.
        match rx.recv() {
            Ok(msg) => inbox.merge(msg),
            // Every frame-side handle dropped: the Drop message was sent
            // with them, and the loop below ends on `stop` regardless.
            Err(_) => inbox.stop = true,
        }
        if inbox.stop {
            break;
        }
        inbox.drain(&rx);
        if let Some(surface_new) = inbox.recreate.take() {
            drop(std::mem::replace(&mut surface, surface_new));
            configured = false;
        }
        if let Some(resize) = inbox.resize.take() {
            // A rebuild drops the chain's textures; the reconfigure that
            // follows is cheap and happens once, however many sizes the
            // drag posted while the desk was blocked.
            configured = false;
            if let Some((width, height)) = resize {
                size = (width, height);
            }
        }
        let Some(frame) = inbox.frame.take() else {
            continue;
        };
        if frame.width == 0 || frame.height == 0 || size.0 == 0 || size.1 == 0 {
            // A panel mid-collapse has no surface to present to; the
            // frame is dropped, not waited on, same as the inline path.
            continue;
        }
        if !configured {
            // Start from the surface's own default config, exactly as the
            // inline path does: format, alpha, colour space and view
            // formats are facts the surface states, not things a desk
            // should guess — then the format the host pinned when it
            // built its surface (kept while offered, the sRGB twin when
            // not, and said aloud when overridden), then the desk's own
            // two laws.
            let Some(mut chain) = surface
                .0
                .get_default_config(&config.adapter, size.0, size.1)
            else {
                log::debug!("desk: surface offers no compatible configuration");
                continue;
            };
            match config.host_format {
                Some(want) => {
                    let formats = surface.0.get_capabilities(&config.adapter).formats;
                    if formats.contains(&want) {
                        chain.format = want;
                    } else {
                        prefer_srgb_format(&mut chain, &surface.0, &config.adapter);
                        log::warn!(
                            "desk: host surface format {want:?} is not offered by this surface \
                             ({formats:?}); configuring {:?} instead",
                            chain.format
                        );
                    }
                }
                None => prefer_srgb_format(&mut chain, &surface.0, &config.adapter),
            }
            // Never wait for the blank. This is the embedded path's
            // founding promise — a guest has no right to hold the
            // thread that drew across a display refresh — restated
            // where it can actually be kept: whatever a
            // compositor-extracted `AutoNoVsync` still costs on a
            // given driver, it is paid here, by the chain's own thread,
            // not on a host's.
            chain.present_mode = PresentMode::AutoNoVsync;
            // Never throttle the poster. A chain that holds N frames
            // admits the N+2nd only after the display has retired one,
            // and that admission is a *wait* — on a blocking present
            // mode inside `present` itself, and on every mode inside
            // `acquire` once the queue is full — a wait that wgpu
            // charges to the whole device (`Queue::present` holds the
            // device's submission lock across the driver call), so a
            // panel posting one frame per beat pays the display's
            // bookkeeping as its own `submit`: measured at 4.7 ms of a
            // 5.3 ms frame on a depth-2 desk, the very wait this thread
            // exists to absorb, wearing the plugin's name. `u32::MAX`
            // is wgpu's word for "as many as the chain will hold" — on
            // Vulkan the image count clamps to the supported maximum —
            // so the chain never holds a poster at the door.
            chain.desired_maximum_frame_latency = u32::MAX;
            // `configure` waits for the device to go quiet, and wgpu's
            // DX12 backend answers a submission that lands during that
            // wait with a validation error — reported, by the default
            // sink, as a panic on this thread, which would kill the
            // presenter and leave the panel frozen at its last frame.
            // So ask the frame side to stand down (a stand-down with an
            // expiry, so this thread dying cannot starve the painter),
            // give the in-flight scene submissions their moment to
            // retire, and rebuild. Whatever configure makes of it —
            // the embedded engine's error sink logs a loss instead of
            // panicking, and the failed chain simply stays unconfigured
            // for the next pass — the stand-down ends here.
            quiesce.store(epoch_ms().saturating_add(QUIESCE_MS), Ordering::Release);
            std::thread::sleep(std::time::Duration::from_millis(2));
            surface.0.configure(&device, &chain);
            quiesce.store(0, Ordering::Release);
            configured = true;
        }
        // The burst: acquire, blit, submit, present, back to the wait
        // for the next post. With the chain unthrottled these calls
        // answer at once and hold the device lock for the microsecond
        // of an actual submission; where a driver still extracts a
        // wait — a mode that promises otherwise, a compositor
        // admitting at its own rate — it belongs to this thread alone.
        let acquired = surface.0.get_current_texture();
        let suboptimal = matches!(acquired, CurrentSurfaceTexture::Suboptimal(_));
        match acquired {
            CurrentSurfaceTexture::Success(output) | CurrentSurfaceTexture::Suboptimal(output) => {
                let view = output
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
                    label: Some("desk blit"),
                });
                {
                    let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                        label: Some("desk blit pass"),
                        color_attachments: &[Some(RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: LoadOp::Clear(wgpu::Color::BLACK),
                                store: StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(&frame.pipeline);
                    pass.set_bind_group(0, &frame.bind_group, &[]);
                    pass.draw(0..6, 0..1);
                }
                queue.submit([encoder.finish()]);
                queue.present(output);
                if suboptimal {
                    // The chain no longer fits the surface it presents
                    // to: rebuild it before the next pass. The inline
                    // path reconfigures through frost's resize machinery;
                    // here there is nothing else to ask — the size the
                    // desk has is the size it configures.
                    configured = false;
                }
            }
            failure => {
                // Same classification the inline acquire keeps: timeout
                // and occlusion are waits, not wounds — skip and let the
                // next post wake us again, with the chain left standing.
                // Outdated means the chain no longer fits; Lost is the
                // host's rebuild dance, and the flag is how the frame
                // side hears it.
                let (reason, recovery) = surface_failure(&failure);
                match recovery {
                    SurfaceRecovery::Retry => {}
                    SurfaceRecovery::Reconfigure => configured = false,
                    SurfaceRecovery::Recreate => {
                        configured = false;
                        lost.store(true, Ordering::Relaxed);
                    }
                }
                log::debug!("desk: {reason}");
            }
        }
    }
    // No stand-down outlives the thread that asked for it.
    quiesce.store(0, Ordering::Release);
    // The surface goes here, on this thread, before the cloned device
    // this thread holds drops with the function's scope.
    drop(surface);
}

#[cfg(test)]
mod tests {
    use super::*;

    // `DeskFrame` and `SurfaceSend` wrap GPU objects no GPU-less test can
    // build, so these tests put the channel's words to the inbox without
    // them: the sorting law is the part with opinions, and the two
    // payload-carrying slots each hold one line (`= Some(…)`) with none
    // to check. The live proof of those is the probe rack itself.

    /// The self-healing law of the quiesce stamp: it holds while fresh
    /// (the desk is rebuilding and the frame side must not submit), and
    /// it lapses on its own if the desk dies mid-rebuild — a dead
    /// presenter must never be a reason to stop painting forever.
    #[test]
    fn a_quiesce_holds_while_fresh_and_lapses_when_the_desk_dies() {
        assert!(!quiesce_active(0, 1_000), "no stamp, no stand-down");
        assert!(
            quiesce_active(1_200, 1_000),
            "a stamp expiring in the future holds the frame side"
        );
        assert!(
            quiesce_active(1_001, 1_000),
            "one millisecond of promise is still a promise"
        );
        assert!(
            !quiesce_active(1_000, 1_000),
            "at the expiry instant the frame side is free again"
        );
        assert!(
            !quiesce_active(999, 1_000),
            "a stamp left behind by a dead desk lapses and starves nobody"
        );
    }

    #[test]
    fn a_resize_burst_coalesces_to_the_newest_size() {
        // A border drag posts a size per step while the desk is blocked
        // in a present; the chain must rebuild once, for the last one.
        let (tx, rx) = channel();
        let mut inbox = Inbox::default();
        for width in [100, 200, 300] {
            tx.send(DeskMsg::Resize { width, height: 40 }).unwrap();
        }
        inbox.drain(&rx);
        assert_eq!(inbox.resize, Some(Some((300, 40))));
    }

    #[test]
    fn stop_is_sticky_across_the_drain() {
        let (tx, rx) = channel();
        let mut inbox = Inbox::default();
        tx.send(DeskMsg::Stop).unwrap();
        tx.send(DeskMsg::Resize {
            width: 1,
            height: 1,
        })
        .unwrap();
        inbox.drain(&rx);
        assert!(inbox.stop, "nothing outranks closing the desk");
    }

    #[test]
    fn drain_leaves_the_channel_empty() {
        let (tx, rx) = channel();
        let mut inbox = Inbox::default();
        tx.send(DeskMsg::Stop).unwrap();
        inbox.drain(&rx);
        assert!(
            rx.try_recv().is_err(),
            "the desk takes everything waiting; the pass works from the inbox alone"
        );
    }
}
