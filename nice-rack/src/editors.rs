//! Standalone native editor windows, driven by frost's existing event loop.
use crate::{EditorGeometry, routing::NodeId, runtime::Runtime};
use std::{collections::BTreeMap, sync::Arc};
use winit::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::WindowEvent,
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};
#[cfg(any(target_os = "linux", test))]
mod request;
#[cfg(target_os = "linux")]
pub(crate) mod x11;
/// The frame an editor hangs from.
///
/// Normally that is a window of frost's own loop, and the plugin is attached
/// to its handle directly. On Wayland it is not: the CLAP GUI API can name an
/// X11, Win32 or Cocoa parent and nothing else, so a frost window — a Wayland
/// surface — is not something a plugin will accept as an editor's parent, and
/// the frame comes from the X11 loop in `x11` instead.
enum Frame {
    Winit(Arc<Window>),
    #[cfg(target_os = "linux")]
    X11(x11::Frame),
}
/// The editor frame's size pump: move the plugin's GUI child to the
/// rectangle the sizing loop is about to give the frame, before that
/// rectangle is shown.
///
/// The frame has no content of its own — the plugin's child window *is*
/// the content — so pumping the frame means pumping the child: `MoveWindow`
/// takes effect synchronously, the child's `WM_SIZE` makes the plugin
/// resize and paint there and then, and when the frame's rectangle lands
/// on screen the child already fills it drawn. Without this the news
/// travels the long way (`frame → host → CLAP → plugin → child`), one
/// event-loop beat behind the compositor's stretched picture of the old
/// one — the black edge at a drag's growing border.
///
/// `context` is the frame's own `HWND`, the integer attach was handed.
#[cfg(windows)]
#[expect(unsafe_code, reason = "the `Pump` contract requires an `unsafe fn`")]
// SAFETY: called only from the frame's own window procedure, on the
// thread that owns it, with the `HWND` this module attached; moving the
// frame's children is exactly what the `Resized` arm below does, one
// message earlier.
unsafe extern "system" fn fill_ahead(context: *mut std::ffi::c_void, width: u32, height: u32) {
    let moved = rack_window_input::fill_plugin_child_at(context as isize, width, height);
    // The trace of the one line the pump pays per mouse message: the
    // feature gates the call itself, so a shipped build does not even
    // format inside the sizing loop.
    #[cfg(feature = "trace")]
    pump_trace(&format!("fill_ahead {width:>4}x{height:<4} moved={moved}"));
    #[cfg(not(feature = "trace"))]
    let _ = moved;
}

/// One line to the `NICE_TRACE` file when the `trace` feature is compiled
/// in and the variable names one; silent otherwise. The pump calls run
/// inside a sizing loop, where an unasked-for file write is a stall nobody
/// wanted. The cold call sites — once per frame open — format for this
/// even with the feature off; the hot one above gates its own call.
#[cfg(windows)]
fn pump_trace(line: &str) {
    #[cfg(feature = "trace")]
    {
        use std::io::Write;
        let Ok(path) = std::env::var("NICE_TRACE") else {
            return;
        };
        if path.is_empty() {
            return;
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
    #[cfg(not(feature = "trace"))]
    let _ = line;
}

/// One hosted editor's share of the rack's beat, as the beat measured it.
///
/// [`Windows::poke`] paints a host-paced child inline — `UpdateWindow` runs
/// the panel's whole draw inside the call — and the number kept is the
/// panel's own: what it drew, from after its surface acquire to its command
/// submission, reported across the window property
/// (`nice_common::frame::report_paint`) the moment the poke returns. The
/// swap chain's waits — the driver admitting a frame — are excluded from
/// that span by the arrangement, because the beat pays for them and already
/// says so in the header's own numbers; a panel built before the
/// arrangement answers nothing, and the call's wall clock, which carries
/// those waits, stands in. `average_ms` is a frame-to-frame mean (first
/// paint starts it, each later one pulls it a tenth of the way) *as of the
/// last frame that answered* — a mean with no fresh sample is a history
/// book, and the card must not wear one as news, so [`Self::aged`] fades
/// what a reader sees by a half-life of rest: a feed that stops visibly
/// darkens out of the bar within a second instead of holding, frozen,
/// whatever the last poke happened to measure (and the first frames of an
/// editor are dear — pipelines, atlases, fonts — so a frozen mean is dear
/// too). `total_ms` and `frames` are the accumulated render time behind
/// it, and `peak_ms` the worst beat since the editor opened: history, in
/// the tooltip's words, honestly kept.
#[derive(Clone, Copy, Default)]
pub(crate) struct Paint {
    pub average_ms: f64,
    pub peak_ms: f64,
    pub total_ms: f64,
    pub frames: u64,
    /// When a poke last heard from this editor. `None` only before the
    /// first sample, when there is nothing yet to age.
    seen: Option<std::time::Instant>,
    #[cfg(target_os = "macos")]
    last_work_us: u64,
}

/// What a rest of one half-life costs the displayed mean: halved. A
/// poke that misses a frame or two (a border held, a claim of ownership
/// for a beat) barely moves it; a feed that has truly stopped goes dark
/// in seconds.
#[cfg(any(not(target_os = "macos"), test))]
const PAINT_REST_HALF_LIFE: f64 = 0.5;

impl Paint {
    /// Account for all child draws since the last Rack draw, even when the
    /// two windows are paced by different display links.
    #[cfg(target_os = "macos")]
    pub(crate) fn observe_work(&mut self, work_us: u64) -> (Self, u64) {
        let last = std::mem::replace(&mut self.last_work_us, work_us);
        let delta = work_us.checked_sub(last).unwrap_or(work_us);
        self.observe(delta as f64 / 1000.0);
        (*self, delta)
    }

    /// One measured paint. Kept apart from the Win32 calls so the ledger's
    /// arithmetic is testable without a window — or a display.
    pub(crate) fn observe(&mut self, ms: f64) {
        if self.frames == 0 {
            self.average_ms = ms;
        } else {
            self.average_ms += (ms - self.average_ms) * 0.1;
        }
        self.peak_ms = self.peak_ms.max(ms);
        self.total_ms += ms;
        self.frames += 1;
        self.seen = Some(std::time::Instant::now());
    }
    /// The mean as it deserves to be read at `now`: untouched while the
    /// feed ran at this instant, halved for every half-life of silence
    /// since. The accumulations ride out untouched — they are what they
    /// are, and say when they were.
    #[cfg(any(not(target_os = "macos"), test))]
    pub(crate) fn aged(&self, now: std::time::Instant) -> f64 {
        match self.seen {
            Some(seen) if self.frames > 0 => {
                let rest = now.saturating_duration_since(seen).as_secs_f64();
                self.average_ms * 0.5f64.powf(rest / PAINT_REST_HALF_LIFE)
            }
            _ => self.average_ms,
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn cumulative_paint_counts_only_new_work_between_rack_frames() {
    let mut paint = Paint::default();
    assert_eq!(paint.observe_work(1200).1, 1200);
    assert_eq!(paint.observe_work(3300).1, 2100);
    assert_eq!(paint.observe_work(3300).1, 0);
    assert!((paint.total_ms - 3.3).abs() < 1e-9);
}

/// What one poke's measurement means, given who is answering and who has
/// answered before: the panel's own microseconds when they arrive, the
/// dispatch's wall clock only for a panel built before the arrangement, and
/// deliberate silence — no sample at all, aging alone tells the story — for
/// a panel that knows the contract but cannot show it this frame because
/// its child handle is mid-recreation.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    Reported(f64),
    Wall(f64),
    Silence,
}

fn paint_sample(keeps_contract: bool, reported: Option<u64>, wall_ms: f64) -> Sample {
    match reported {
        Some(microseconds) => Sample::Reported(microseconds as f64 / 1000.0),
        None if keeps_contract => Sample::Silence,
        None => Sample::Wall(wall_ms),
    }
}

/// The frames the beat visits, in dispatch order: the plan's own order
/// first — a panel then always paints after every panel upstream of it, so
/// the per-card paint times read like the chain's own timing strip, in the
/// order the graph runs — and any open frame the plan does not name last,
/// in id order. The plan is asked for as a slice and the open set as a map
/// of ids so this decides without touching a window: what it may not find
/// on the screen it finds in what the caller hands it.
fn target_order(plan: &[NodeId], open: &std::collections::BTreeSet<NodeId>) -> Vec<NodeId> {
    let mut order: Vec<NodeId> = plan
        .iter()
        .filter(|id| open.contains(id))
        .copied()
        .collect();
    let taken: std::collections::BTreeSet<NodeId> = order.iter().copied().collect();
    order.extend(open.difference(&taken).copied());
    order
}

/// Whether the system's sizing loop holds this frame right now — the
/// user is dragging its border or title bar at this moment. The frame's
/// pump watches the loop's enter and exit messages, so its table is the
/// nearest thing to a direct answer; and it is exactly the frames that
/// pump watches whose `Resized` events arrive mid-drag, interleaved
/// with the loop's own steps.
#[cfg(windows)]
fn frame_is_sizing(window: &Window) -> bool {
    rack_window_input::window_hwnd(window).is_some_and(frost::embedded::is_sizing)
}

#[cfg(target_os = "macos")]
fn frame_is_sizing(window: &Window) -> bool {
    nice_common::window_layout(window)
        .ok()
        .flatten()
        .is_some_and(|layout| layout.live_resize)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn frame_is_sizing(_window: &Window) -> bool {
    false
}
#[derive(Default)]
pub(crate) struct Windows {
    windows: BTreeMap<NodeId, Frame>,
    #[cfg(target_os = "macos")]
    drag_aspects: BTreeMap<NodeId, nice_common::HostedDragAspect>,
    /// The children the rack stamped with the host's beat mark at open —
    /// the family's own panels. The mark lives on a window handle, and a
    /// handle recreated under the stamp arrives unmarked; this ledger is
    /// what tells `poke` to re-claim one of its own instead of leaving a
    /// panel painted for a host that vanished — a white window nobody
    /// owns. A third-party child never enters it and keeps its own clock.
    stamped: std::collections::BTreeSet<NodeId>,
    /// The editors that have answered the paint arrangement at least once —
    /// panels that demonstrably know the contract, as opposed to ones built
    /// before it existed. The distinction decides what a silent frame means:
    /// for a contract-keeping panel, silence is the child handle mid-churn
    /// (a recreate wipes the property with it), and the wall-clock stand-in
    /// would feed the ledger the panel-thread wake-up and the swap chain's
    /// waits — the very time the contract exists to exclude — poisoning an
    /// EMA that should hold nothing but paint. For a panel that has never
    /// answered, the stand-in is all there is to read.
    contract_keeping: std::collections::BTreeSet<NodeId>,
    pending: Vec<NodeId>,
    /// The editors the user is asking for, as this layer understands it.
    ///
    /// A CLAP editor cannot outlive the instance it is attached to, and a roster
    /// edit still takes the chain down — but the plugins it did not touch come
    /// back as the same plugins (`LiveSession::reusing` carries them), so their
    /// editors sit through it untouched. What is left to remember is the rest: a
    /// node whose instance had to be built again loses the frame that was opened
    /// for the instance before it, and nobody asked for that either. So an id
    /// stays in here for as long as its owner wants the window, through every
    /// rebuild and through a rollback that rebuilds the old chain, and leaves when
    /// the user closes the editor, when the plugin closes it, when its card is
    /// gone, or when the rack itself quits. Everything on screen or on its way is
    /// in here; the reverse is not true while a rebuild has the chain down.
    wanted: Vec<NodeId>,
    /// Frames the user closed while no chain was on the transport to take the
    /// editor down with them.
    ///
    /// The frame is the rack's and goes at once; the editor belongs to a plugin
    /// instance that is off the transport in a session nothing is asking anything
    /// of, and `Owner` is the one that destroys it. These ids wait for a session
    /// to hand them back to, which keeps a plugin from being asked to destroy its
    /// interface while its audio is still being pulled.
    dismissed: Vec<NodeId>,
    /// Frames a border drag ended on while negotiation stood down (see the
    /// `Resized` arm). The size the cursor left the frame at still has to be
    /// agreed with the plugin — but only once the sizing loop lets the frame
    /// go, which is what `settle_drags` waits for.
    settle: Vec<NodeId>,
    /// Per-editor paint times, in card order of merit: what each panel
    /// reported for the last frame the host's beat forced on it. Entries
    /// live exactly as long as their frames; the card wears the average
    /// and the budget tooltip the rest.
    paints: BTreeMap<NodeId, Paint>,
    /// The second windowing loop, up only when frost itself runs on Wayland and
    /// an editor has been asked for. A start that fails (no XWayland) is retried
    /// at the next asking rather than remembered as broken.
    #[cfg(target_os = "linux")]
    x11: Option<x11::Service>,
    #[cfg(target_os = "linux")]
    x11_starting: Option<request::Request<x11::Service>>,
    #[cfg(target_os = "linux")]
    x11_pending: BTreeMap<NodeId, x11::OpenRequest>,
    /// Whether frost's window is a Wayland surface, read once from its own
    /// handle. `None` means not yet looked.
    #[cfg(target_os = "linux")]
    wayland_shell: Option<bool>,
}
impl Windows {
    /// Read once, from frost's own window, whether the rack runs on Wayland —
    /// the only case whose editors need the second loop.
    ///
    /// The question is asked of a real window's handle rather than of an
    /// environment variable because that handle is precisely what the plugin
    /// would be handed: no handle, or a non-Wayland one, and the rack's own
    /// windows keep parenting editors the ordinary way.
    #[cfg(target_os = "linux")]
    pub fn probe_shell(&mut self, window: Option<&Window>) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if self.wayland_shell.is_some() {
            return;
        }
        if let Some(window) = window
            && let Ok(handle) = window.window_handle()
        {
            self.wayland_shell = Some(matches!(handle.as_raw(), RawWindowHandle::Wayland(_)));
        }
    }
    /// Everywhere but Linux the rack's one loop can parent every editor, so
    /// there is nothing to find out.
    #[cfg(not(target_os = "linux"))]
    pub fn probe_shell(&mut self, window: Option<&Window>) {
        let _ = window;
    }
    /// What the editor button asks for: open the editor, or bring a live one
    /// to the front, which is what the `pending` pass below does with an id it
    /// already has a window for.
    pub fn open(&mut self, id: NodeId) {
        // Asking is what `wanted` remembers, so a rebuild that lands between
        // this click and the frame that would have built the window cannot
        // swallow the request along with the queue it was sitting in.
        if !self.wanted.contains(&id) {
            self.wanted.push(id);
        }
        if !self.pending.contains(&id) {
            self.pending.push(id);
        }
    }
    /// Queue every wanted editor that is not already on screen, which is what
    /// buys back the ones a rebuild took away. Called every frame, so an id
    /// with a live window is left alone: a `pending` entry against a window
    /// that exists means taking the focus to it every frame.
    fn requeue_wanted(&mut self) {
        let wanted = std::mem::take(&mut self.wanted);
        for &id in &wanted {
            if !self.windows.contains_key(&id) && !self.pending.contains(&id) {
                self.pending.push(id);
            }
        }
        self.wanted = wanted;
    }
    /// Stop remembering an editor the user is finished with, so the next
    /// rebuild does not bring it back. The window belongs to the caller, and by
    /// the time this runs it is gone.
    fn forget(&mut self, id: NodeId) {
        #[cfg(target_os = "linux")]
        self.x11_pending.remove(&id);
        self.wanted.retain(|wanted| *wanted != id);
        self.pending.retain(|pending| *pending != id);
        self.settle.retain(|dragged| *dragged != id);
        #[cfg(target_os = "linux")]
        if self.wanted.is_empty() && self.x11.is_none() {
            self.x11_starting = None;
        }
    }
    /// Take a frame down without giving up on the editor. The plugin its editor
    /// was drawn by is gone; the card that names that plugin is still in the rack,
    /// and the instance built for it now is as willing a host as the one before
    /// it, so `wanted` keeps the id and `requeue_wanted` asks again — in the same
    /// frame this one comes down. A frame from the X11 loop is handed back to
    /// that loop to take down; it belongs to a thread this one cannot touch.
    fn close_window(&mut self, id: NodeId) {
        #[cfg(target_os = "linux")]
        if matches!(self.windows.get(&id), Some(Frame::X11(_)))
            && let Some(service) = &self.x11
        {
            service.close(id);
        }
        // Unarm the drag pump with the frame it pumped. The window's own
        // destroy message would do this too (`fill_ahead`'s pump lives in
        // a table the destroy message prunes), but asking is honest
        // hygiene: the pump stops the moment the frame is finished with.
        #[cfg(windows)]
        if let Some(Frame::Winit(window)) = self.windows.get(&id)
            && let Some(hwnd) = rack_window_input::window_hwnd(&**window)
        {
            frost::embedded::detach_size_pump(hwnd);
            let _ = window_position::unlock(&**window);
        }
        self.settle.retain(|dragged| *dragged != id);
        #[cfg(target_os = "macos")]
        self.drag_aspects.remove(&id);
        self.windows.remove(&id);
        self.paints.remove(&id);
    }
    /// Close every frame whose plugin no longer has an editor.
    ///
    /// An untouched plugin keeps its instance across a roster edit, and its window
    /// keeps standing; a node that had to be built again does not, and the frame
    /// left over it is a window around nothing, since the instance it was opened
    /// for was retired along with the chain before it. The card that is gone
    /// entirely is caught by the same question — it has no instance to answer —
    /// and its id leaves `wanted` one step later, with the pending pass that finds
    /// no card to build a window for.
    fn close_orphaned(&mut self, runtime: &mut Runtime) {
        let orphaned: Vec<NodeId> = runtime
            .session
            .as_ref()
            .map(|session| {
                self.windows
                    .keys()
                    .copied()
                    .filter(|id| !session.has_editor(*id))
                    .collect()
            })
            .unwrap_or_default();
        if orphaned.is_empty() {
            return;
        }
        self.capture(runtime);
        for id in orphaned {
            self.close_window(id);
        }
    }
    pub fn capture(&self, runtime: &mut Runtime) {
        for (&id, frame) in &self.windows {
            match frame {
                Frame::Winit(window) => {
                    if window.inner_size().width == 0 || window.inner_size().height == 0 {
                        continue;
                    }
                    let logical = window.inner_size().to_logical::<u32>(window.scale_factor());
                    runtime.editor_geometry.insert(
                        id,
                        EditorGeometry {
                            position: window.outer_position().ok().map(|p| [p.x, p.y]),
                            size: [logical.width, logical.height],
                        },
                    );
                }
                #[cfg(target_os = "linux")]
                Frame::X11(frame) => {
                    // The frame's live size is what the loop last reported
                    // through `pump_worker`; this thread cannot ask a window it
                    // does not own.
                    if frame.inner[0] == 0 || frame.inner[1] == 0 {
                        continue;
                    }
                    let logical = PhysicalSize::new(frame.inner[0], frame.inner[1])
                        .to_logical::<u32>(frame.scale);
                    runtime.editor_geometry.insert(
                        id,
                        EditorGeometry {
                            position: frame.outer,
                            size: [logical.width, logical.height],
                        },
                    );
                }
            }
        }
    }
    /// Hand the display's beat to the hosted editors: damage each
    /// host-paced child and let it paint, inline, right here — once every
    /// two frames per panel, staggered as below, so a frame pays at most
    /// one panel's wait.
    ///
    /// `plan` is the card order the DSP runs its chain in, and the visit
    /// follows it (see `target_order`), so a panel paints after every panel
    /// upstream of it and the per-card paint times read like the chain's own
    /// timing strip, in the order the graph runs. A child is visited only
    /// when it carries the mark the `open` path stamps (`host_paces`) — a
    /// third-party child was never stamped and keeps whatever clock its own
    /// toolkit and host make for it — and has not claimed the beat back for
    /// itself (`paced_by_owner`), the family's standing promise that a
    /// self-pacing editor is never painted twice in one beat.
    ///
    /// A stamped panel left baseview's redraw timer unarmed at its last
    /// draw, so the poke it meets *is* its next frame: `repaint_now` runs
    /// the panel's entire paint inside the call, on this thread, which is
    /// what makes `paint`'s numbers each panel's own and nothing else's.
    /// The call belongs at the end of a drawn frame, just before the
    /// present that carries the new pictures to the screen. Off Windows no
    /// mark is ever stamped and this walks the frames doing nothing —
    /// every panel there kept its own clock.
    ///
    /// Each inline repaint stamps the child's poke tick
    /// (`nice_common::frame::note_poke`), and the paint helper the CLAP door
    /// started beside the editor stands down for a fresh one: this loop is
    /// the child's drummer while it runs, and the helper's is the child's
    /// drummer the moment this loop goes quiet — one drummer per child,
    /// never both, which is the law a nested rack's 117 fps once broke.
    ///
    /// A desk-backed panel acquires, presents and waits on a thread of
    /// frost's own (see `frost::backend::desk`), so what `repaint_now`
    /// runs on *this* thread is the panel's draw and submission — half a
    /// millisecond measured at the panel (p50 1.5 ms, `present` `0 of 0`
    /// here) — and every open editor is therefore poked every frame.
    /// A law stood here first, rationing panels to every other rack
    /// frame, at most one per frame, because the inline chain call the
    /// poke carried waited about a beat for the compositor and every
    /// panel painted every frame was a rack present landing a beat past
    /// its deadline (measured then: 116 fps paced against 60.1
    /// juddering). That era's numbers turned out to be drawn on a rig
    /// whose driver override had vsync forced off — the beat they
    /// describe was queue backpressure, not retrace — and the desk
    /// moved the waits themselves off this thread; what remains of the
    /// rationing is a panel painting at half the refresh for nothing.
    /// The header's miss counter is the check on this claim, every
    /// frame, with editors open.
    pub fn poke(&mut self, plan: &[NodeId]) {
        use std::time::Instant;
        let open: std::collections::BTreeSet<NodeId> = self.windows.keys().copied().collect();
        for id in target_order(plan, &open) {
            let Some(Frame::Winit(window)) = self.windows.get(&id) else {
                continue;
            };
            let Some(child) = rack_window_input::plugin_child(&**window) else {
                continue;
            };
            if nice_common::frame::paced_by_owner(child) {
                continue;
            }
            if !nice_common::frame::host_paced(child) {
                // A third-party child was never stamped and keeps
                // whatever clock its own host offers: stand down. But
                // one of ours that lost the mark — the child recreated
                // under the stamp — has its beat re-claimed here, on
                // the handle that exists now, and is painted on this
                // same frame: a panel that believes the host paces
                // must never find an unmarked pair of hands, because
                // it then paints for nobody and its frame stays the
                // colour of its background.
                if !cfg!(windows) || !self.stamped.contains(&id) {
                    continue;
                }
                nice_common::frame::host_paces(child);
            }
            let begun = Instant::now();
            if rack_window_input::repaint_now(child) {
                // Say so on the child, for the paint helper the CLAP door
                // started with the editor: a poke this fresh means the
                // child's display beat is already answered from here, and
                // the helper's forced `WM_PAINT` would be the same frame a
                // second time — the sum a nested rack read as 117 fps. The
                // helper watches the age; this panel's draw goes quiet when
                // a drag or a closed window stops it, and the helper takes
                // the child back exactly then.
                nice_common::frame::note_poke(child);
                // The panel's own number, kept if it gave one: what it
                // drew, from after its surface acquire to its submission
                // (see `nice_common::frame::report_paint`) — a skipped
                // frame answers zero, and only the painting thread can
                // tell drew from waited. This dispatch — the older,
                // rougher number, which carries the wake-up of the panel's
                // thread and the swap chain's waits as well, whatever the
                // driver happened to be admitting — stands in only for a
                // panel built before the arrangement, which answered
                // nothing. `contract_keeping` is what makes *only* true:
                // a panel that has answered once goes silent only when its
                // handle is mid-churn, and such a frame is skipped rather
                // than measured by this stand-in.
                let keeps = self.contract_keeping.contains(&id);
                match paint_sample(
                    keeps,
                    nice_common::frame::last_paint(child),
                    begun.elapsed().as_secs_f64() * 1000.0,
                ) {
                    Sample::Reported(ms) => {
                        // A panel that answers is a panel that knows the
                        // arrangement: from now on its stand-in is retired,
                        // whatever the next frame does.
                        self.contract_keeping.insert(id);
                        self.paints.entry(id).or_default().observe(ms);
                    }
                    Sample::Wall(ms) => self.paints.entry(id).or_default().observe(ms),
                    // No news beats false news: the mean keeps aging, and
                    // an aging mean says *quiet* rather than *expensive*.
                    Sample::Silence => {}
                }
            }
        }
        self.paints.retain(|id, _| self.windows.contains_key(id));
        self.stamped.retain(|id| self.windows.contains_key(id));
        self.contract_keeping
            .retain(|id| self.windows.contains_key(id));
    }
    /// What the beat last measured for one card's editor, aged to this
    /// instant: an editor whose feed stopped fades out of the bars within
    /// a second or two rather than wearing its last sample forever.
    #[cfg(not(target_os = "macos"))]
    pub fn paint(&self, id: NodeId) -> Option<Paint> {
        let mut paint = *self.paints.get(&id)?;
        paint.average_ms = paint.aged(std::time::Instant::now());
        Some(paint)
    }

    #[cfg(target_os = "macos")]
    pub fn sample_paint(&mut self, id: NodeId) -> Option<(Paint, u64)> {
        let Frame::Winit(window) = self.windows.get(&id)?;
        let micros = nice_common::editor_work_total(&**window)?;
        Some(self.paints.entry(id).or_default().observe_work(micros))
    }
    /// Whether the rack owes some hosted editor its beat. Only the beat's
    /// absence should ever stop the canvas from drawing (see
    /// `RackUi::render_when_occluded`).
    pub fn editors_open(&self) -> bool {
        !self.windows.is_empty()
    }
    /// Wear each plugin's own caption on the frame we built for it.
    ///
    /// A panel built on `nice-plugin` states what it is showing — `Nice Echo -
    /// Drum Classic 1` — and neither CLAP nor VST3 gives a plugin any way to ask
    /// a host to put that on a window, so it publishes the words on its own
    /// child window and marks them as an offer (`nice_common::frame::offer_title`).
    /// Accepting an offer is this thread's work twice over: the frame and the
    /// child inside it are both owned here, so reading the words and renaming the
    /// frame are calls rather than messages sent to a thread that may be busy
    /// with a paint.
    ///
    /// A third-party editor offers nothing, so nothing is taken: the frame keeps
    /// the card's name and the plugin keeps whatever it prints inside itself —
    /// which is also what our own panels do on a platform without the mark, or in
    /// a host that does not know the arrangement.
    fn sync_titles(&mut self) {
        for frame in self.windows.values() {
            match frame {
                Frame::Winit(window) => {
                    let Some(child) = rack_window_input::plugin_child(window.as_ref()) else {
                        continue;
                    };
                    if let Some(caption) = nice_common::frame::take_title(child) {
                        trace_open(&format!("frame wears: {caption}"));
                        window.set_title(&caption);
                    }
                }
                #[cfg(target_os = "linux")]
                // The X11 shim has no window text to read, so there is nothing to
                // take there; those frames wear the card's name.
                Frame::X11(_) => {}
            }
        }
    }
    /// Give the keyboard to the editor that asked for it, while its frame is
    /// the focused window and the child does not already hold the keys.
    ///
    /// A frame's keys belong to nobody in the frame: the frame has no content,
    /// the plugin's child window *is* the content, and Windows sends keys to
    /// the focused window — which a click leaves here, a window with nothing
    /// to type into. So where the child carries the
    /// [`nice_common::frame::takes_keys`] mark, the focus goes to the child
    /// (`hand_keys` is that module's two-queue hand), and every later press
    /// arrives at the plugin's own
    /// window procedure without this loop ever touching a key event. A
    /// third-party child carries no mark and nothing is taken from the frame
    /// for it — the old silence, kept on purpose for windows whose hosts
    /// make their own arrangements.
    #[cfg(windows)]
    fn sync_keys(&mut self) {
        for frame in self.windows.values() {
            match frame {
                Frame::Winit(window) => {
                    if !window.has_focus() {
                        continue;
                    }
                    let Some(child) = rack_window_input::plugin_child(window.as_ref()) else {
                        continue;
                    };
                    if nice_common::frame::takes_keys(child)
                        && !nice_common::frame::keys_held(child)
                    {
                        // Nothing to do with the answer: a hand that failed is
                        // tried again next round by this same glance, which is
                        // also how a child that is not focusable yet (a hidden
                        // editor, say) is caught the moment it is.
                        nice_common::frame::hand_keys(child);
                    }
                }
                #[cfg(target_os = "linux")]
                // The X11 shim's frames have no Win32 child to hand anything
                // to; that platform's keys go wherever its own loop sends them.
                Frame::X11(_) => {}
            }
        }
    }
    pub fn close(&mut self, runtime: &mut Runtime) {
        #[cfg(target_os = "linux")]
        {
            self.x11_pending.clear();
            self.x11_starting = None;
        }
        self.capture(runtime);
        if let Some(session) = &mut runtime.session {
            session.close_editors();
        }
        if runtime.closing {
            // Quitting is the one interruption after which nothing is asked for
            // again: the rack is not coming back with a chain to build.
            self.wanted.clear();
        }
        #[cfg(target_os = "linux")]
        if let Some(service) = &self.x11 {
            // The plugins have released every editor by now, so the frames can
            // go. When the rack itself is quitting the loop goes with them: it
            // exists for no one after this.
            for (&id, frame) in &self.windows {
                if matches!(frame, Frame::X11(_)) {
                    service.close(id);
                }
            }
            if runtime.closing {
                service.quit();
            }
        }
        #[cfg(target_os = "macos")]
        self.drag_aspects.clear();
        self.windows.clear();
        self.pending.clear();
        self.paints.clear();
        // Every editor this session had is gone with `close_editors` above, so
        // none of them is waiting to be told about a frame that already fell.
        self.dismissed.clear();
    }
    pub fn service(&mut self, event_loop: &ActiveEventLoop, runtime: &mut Runtime) {
        if runtime.closing {
            self.close(runtime);
            return;
        }
        // The second loop's news is taken even while the chain is down: a frame
        // the user closed during a rebuild belongs to the session the next
        // chain restores, exactly like a frost frame closed in `event`.
        self.pump_worker(runtime);
        if runtime.busy() || runtime.session.is_none() {
            // The chain is down and the next one is on its way, and there is
            // nothing here to do in the meantime. A window whose instance was
            // carried is attached to a plugin that is merely off the transport;
            // one whose instance was not is judged against the chain that
            // replaces this, which is the first thing that happens when there is
            // a session to judge it by again.
            return;
        }
        self.close_orphaned(runtime);
        // Anything the user still wants that the rebuild took away goes back
        // on the queue: dropping a plugin into the rack is not a request to
        // close the editors of the plugins that were already there.
        self.requeue_wanted();
        // Drags that ended while negotiation stood down come to terms with
        // their plugins here — once, and only once, the sizing loop has let
        // the frame go.
        self.settle_drags(runtime);
        // What each panel has to say about itself, worn by the frame we built
        // for it where the panel offers it.
        self.sync_titles();
        // And the keyboard, handed to the editor that asked for it while its
        // frame holds the focus the click gave it.
        #[cfg(windows)]
        self.sync_keys();
        if let Some(session) = &mut runtime.session {
            for id in std::mem::take(&mut self.dismissed) {
                session.close_editor(id);
            }
            for (id, event) in session.editor_events() {
                if self.windows.contains_key(&id) {
                    match event {
                        nice_clap_host::EditorEvent::Resize(w, h) => match self.windows.get(&id) {
                            Some(Frame::Winit(window)) => {
                                let _ = window.request_inner_size(api_size(window, [w, h]));
                            }
                            #[cfg(target_os = "linux")]
                            Some(Frame::X11(_)) => {
                                if let Some(service) = &self.x11 {
                                    service.resize(id, [w, h]);
                                }
                            }
                            None => {}
                        },
                        nice_clap_host::EditorEvent::Show | nice_clap_host::EditorEvent::Hide => {
                            let visible = matches!(event, nice_clap_host::EditorEvent::Show);
                            match self.windows.get(&id) {
                                Some(Frame::Winit(window)) => window.set_visible(visible),
                                #[cfg(target_os = "linux")]
                                Some(Frame::X11(_)) => {
                                    if let Some(service) = &self.x11 {
                                        service.visible(id, visible);
                                    }
                                }
                                None => {}
                            }
                        }
                        nice_clap_host::EditorEvent::Closed => {
                            session.close_editor(id);
                            self.close_window(id);
                            self.forget(id);
                        }
                    }
                } else if matches!(event, nice_clap_host::EditorEvent::Show) {
                    self.open(id);
                }
            }
        }
        for id in std::mem::take(&mut self.pending) {
            match self.windows.get(&id) {
                Some(Frame::Winit(window)) => {
                    window.set_visible(true);
                    window.focus_window();
                    continue;
                }
                #[cfg(target_os = "linux")]
                Some(Frame::X11(_)) => {
                    if let Some(service) = &self.x11 {
                        service.visible(id, true);
                        service.focus(id);
                    }
                    continue;
                }
                None => {}
            }
            let Some(card) = runtime.cards.iter().find(|c| c.id == id) else {
                // The card left the rack, and its instance with it, so an
                // editor for it is a window that can never be built again.
                self.forget(id);
                continue;
            };
            let saved = runtime.editor_geometry.get(&id).copied();
            #[cfg(target_os = "linux")]
            if matches!(self.wayland_shell, Some(true)) {
                let name = card.name.clone();
                if let Err(error) = self.open_x11(id, &name, saved, runtime) {
                    self.forget(id);
                    runtime.message = error;
                }
                continue;
            }
            let attributes = Window::default_attributes()
                .with_title(&card.name)
                .with_visible(false)
                .with_inner_size(LogicalSize::new(640.0, 480.0));
            let name = card.name.clone();
            let begun = std::time::Instant::now();
            trace_open(&format!("'{name}': building a frame to hand to the plugin"));
            let result = (|| {
                let window = Arc::new(
                    event_loop
                        .create_window(attributes)
                        .map_err(|e| e.to_string())?,
                );
                trace_open(&format!(
                    "'{name}': frame ready after {} ms",
                    begun.elapsed().as_millis()
                ));
                if let Some(position) = saved.and_then(|g| g.position) {
                    // Discard positions stranded on a disconnected display.
                    if window.available_monitors().any(|m| {
                        let p = m.position();
                        let s = m.size();
                        position[0] >= p.x
                            && position[1] >= p.y
                            && position[0] < p.x + s.width as i32 - 40
                            && position[1] < p.y + s.height as i32 - 40
                    }) {
                        window.set_outer_position(PhysicalPosition::new(position[0], position[1]));
                    }
                }
                let size = saved.map(|g| {
                    api_dimensions(
                        &window,
                        LogicalSize::new(g.size[0], g.size[1]).to_physical(window.scale_factor()),
                    )
                });
                let (size, resizable) = runtime
                    .session
                    .as_mut()
                    .ok_or("Plugin instances are unavailable")?
                    .open_editor(id, window.clone(), size, window.scale_factor())?;
                trace_open(&format!(
                    "'{name}': plugin attached its editor in {} ms, {size:?} resizable {resizable}",
                    begun.elapsed().as_millis()
                ));
                // Claim this child's beat before it has painted once. The
                // panel reads the mark at the end of every draw and leaves
                // baseview's 15 ms redraw timer unarmed when it sees it, so
                // from its very first frame the panel answers the rack's
                // poke and no other clock — and a panel of ours in a host
                // that stamps nothing (every third-party DAW) keeps its
                // timer exactly as before the arrangement existed.
                #[cfg(windows)]
                if let Some(child) = rack_window_input::plugin_child(&*window) {
                    let landed = nice_common::frame::host_paces(child);
                    trace_open(&format!(
                        "'{name}': beat claimed on child {child:#x}, landed {landed}"
                    ));
                }
                window.set_resizable(resizable);
                let _ = window.request_inner_size(api_size(&window, size));
                window.set_visible(true);
                #[cfg(target_os = "macos")]
                if let Some(shape) = runtime
                    .session
                    .as_mut()
                    .and_then(|session| session.editor_shape(id))
                    && let Some(ratio) = shape.ratio
                {
                    // Set constraints on the now-visible Rack-owned frame.
                    let minimum = shape.minimum.unwrap_or([1, 1]).map(f64::from);
                    match nice_common::HostedDragAspect::install(&*window, ratio, minimum) {
                        Ok(lock) => {
                            self.drag_aspects.insert(id, lock);
                        }
                        Err(error) => {
                            trace_open(&format!(
                                "'{name}': could not set native resize ratio: {error}"
                            ));
                        }
                    }
                }
                trace_open(&format!(
                    "'{name}': editor shown, {} ms all told",
                    begun.elapsed().as_millis()
                ));
                Ok::<_, String>(window)
            })();
            match result {
                Ok(window) => {
                    // Arm the drag pump on the frame itself: its sizing
                    // loop runs while the border is held, and every
                    // rectangle it proposes gets its child moved before
                    // the rectangle shows (see `fill_ahead`).
                    //
                    // And ask the plugin what shape it insists on, so the
                    // frame's own sizing loop never proposes another: the
                    // `WM_SIZING` lock edits the drag rect live, the way
                    // the standalone plugin clamps its border drags. A
                    // drag that stays legal never has to snap back when
                    // it ends. The answer is asked once, here: a plugin
                    // that changes the shape it insists on mid-session
                    // keeps this clamp until the frame reopens — accepted,
                    // because a plugin is either freely resizable or
                    // locked and does not switch (see `docs/windows-size-
                    // pump.md`, "A known edge").
                    #[cfg(windows)]
                    if let Some(hwnd) = rack_window_input::window_hwnd(&*window) {
                        let armed = frost::embedded::attach_size_pump(
                            hwnd,
                            fill_ahead,
                            hwnd as *mut std::ffi::c_void,
                        );
                        pump_trace(&format!("frame pump armed hwnd={hwnd} ok={armed}"));
                        let shape = runtime
                            .session
                            .as_mut()
                            .and_then(|session| session.editor_shape(id));
                        pump_trace(&format!("editor shape for {id:?}: {shape:?}"));
                        match shape.and_then(|shape| shape.ratio) {
                            Some(ratio) => {
                                let minimum =
                                    shape.and_then(|shape| shape.minimum).unwrap_or([200, 100]);
                                let locked = window_position::lock_ratio(
                                    &*window,
                                    ratio,
                                    [f64::from(minimum[0]), f64::from(minimum[1])],
                                );
                                pump_trace(&format!("frame {hwnd} ratio lock: {locked:?}"));
                            }
                            None => {
                                let _ = window_position::unlock(&*window);
                            }
                        }
                    }
                    #[cfg(windows)]
                    if rack_window_input::plugin_child(&*window).is_some() {
                        // The open path stamped the beat mark at attach;
                        // the ledger is what later tells `poke` this
                        // child is the rack's own to re-mark should the
                        // handle churn under the stamp.
                        self.stamped.insert(id);
                    }
                    self.windows.insert(id, Frame::Winit(window));
                }
                // A plugin that will not open an editor should not be asked
                // every frame, so the asking ends with the failure.
                Err(error) => {
                    trace_open(&format!(
                        "'{name}': refused after {} ms: {error}",
                        begun.elapsed().as_millis()
                    ));
                    self.forget(id);
                    runtime.message = error;
                }
            }
        }
    }
    /// Ask the plugin what shape a frame may be and, when the answer is not
    /// the size asked for, ask the frame for the answer instead — which
    /// re-enters the `Resized` arm with the corrected size and agrees it
    /// there. True when the frame already wears the agreed size.
    fn negotiate_size(
        &self,
        node: NodeId,
        window: &Window,
        size: [u32; 2],
        runtime: &mut Runtime,
        correct_frame: bool,
    ) -> bool {
        let mut accepted = true;
        if let Some(session) = &mut runtime.session {
            match session.resize_editor(node, size) {
                Ok(adjusted) if correct_frame && adjusted != size => {
                    accepted = false;
                    let _ = window.request_inner_size(api_size(window, adjusted));
                }
                Ok(_) => {}
                Err(error) => runtime.message = error,
            }
        }
        accepted
    }
    /// Agree the sizes of frames whose drag has just ended with their
    /// plugins (see the `Resized` arm for why a running drag is not
    /// negotiated with). A frame still held by its sizing loop is left on
    /// the list for the next beat; a frame that is gone has nothing left to
    /// settle.
    fn settle_drags(&mut self, runtime: &mut Runtime) {
        let settling = std::mem::take(&mut self.settle);
        for node in settling {
            let Some(window) = (match self.windows.get(&node) {
                Some(Frame::Winit(window)) => Some(Arc::clone(window)),
                #[cfg(target_os = "linux")]
                Some(Frame::X11(_)) | None => None,
                #[cfg(not(target_os = "linux"))]
                None => None,
            }) else {
                continue;
            };
            if frame_is_sizing(&window) {
                self.settle.push(node);
                continue;
            }
            let size = api_dimensions(&window, window.inner_size());
            if self.negotiate_size(node, &window, size, runtime, true) {
                rack_window_input::fill_plugin_child(&*window);
            }
        }
    }
    pub fn event(&mut self, id: WindowId, event: &WindowEvent, runtime: &mut Runtime) -> bool {
        // Only frost-loop windows appear here: the X11 loop's windows live on
        // another event loop, and their news reaches the rack through
        // `pump_worker` instead.
        let Some((&node, window)) = self.windows.iter().find_map(|(node, frame)| match frame {
            Frame::Winit(window) if window.id() == id => Some((node, window)),
            _ => None,
        }) else {
            return false;
        };
        match event {
            WindowEvent::CloseRequested => {
                let begun = std::time::Instant::now();
                self.capture(runtime);
                if runtime.busy() || runtime.session.is_none() {
                    self.dismissed.push(node);
                } else if let Some(session) = &mut runtime.session {
                    session.close_editor(node);
                }
                self.close_window(node);
                self.forget(node);
                runtime.persist_document();
                trace_open(&format!(
                    "editor {} closed in {} ms",
                    node.0,
                    begun.elapsed().as_millis()
                ));
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                let window = Arc::clone(window);
                let size = api_dimensions(&window, *size);
                // While the sizing loop holds the frame, the cursor is the
                // authority and `fill_ahead` has drawn its size into the
                // child already; the plugin's answer still describes the
                // size from a round trip ago, and asserting it over every
                // proposed step would rubber-band the frame back each time
                // the user moves the border — which is the flicker this
                // replaced. A drag is agreed with the plugin when the loop
                // has released the frame; see `settle_drags`.
                //
                // Negotiating at rest happens before anything fills the
                // frame: the answer may correct the request — a
                // fixed-ratio plugin answers the cursor's rectangle with
                // its own — and the correction re-enters this arm with the
                // accepted size. Filling first would show the plugin its
                // uncorrected shape, and the negotiation, which starts
                // from what the plugin already is, would then agree with
                // the stretch instead of the ratio.
                let accepted = if frame_is_sizing(&window) {
                    if !self.settle.contains(&node) {
                        self.settle.push(node);
                    }
                    // AppKit already applies the ratio to the outer frame.
                    // Update the child as it changes, and defer any outer
                    // correction (including rounding) until drag end.
                    #[cfg(target_os = "macos")]
                    self.negotiate_size(node, &window, size, runtime, false);
                    true
                } else {
                    self.settle.retain(|dragged| *dragged != node);
                    self.negotiate_size(node, &window, size, runtime, true)
                };
                // Stretch the plugin's GUI over the frame the beat this
                // message arrives, without waiting for the plugin to hear
                // about the size and move it on its own beat: until it does,
                // the patch of frame the child does not cover is an unpainted
                // window, and a drag shows that black at its edge for every
                // step of the round trip. Only the accepted size fills: a
                // frame that moved on to its correction is about to be this
                // arm's guest again with the size the plugin agreed to, and
                // it is that one the screen will show.
                if accepted {
                    rack_window_input::fill_plugin_child(&*window);
                }
                self.capture(runtime);
            }
            WindowEvent::Moved(_) => self.capture(runtime),
            // XWayland hands a drop to the top-level window under the
            // pointer, and this frame is the top-level it chose; the panel's
            // own drop target underneath — which hears the very same drop
            // directly on native X11, where the source picks the deepest
            // `XdndAware` window it can find — is not on the compositor's
            // list. The frame therefore speaks the drop down the wire itself
            // ([`rack_window_input::deliver_file_drop`]), and the hover
            // siblings are consumed rather than answered: the outer rack's
            // canvas must not light a drop preview for a file this frame's
            // plugin is being handed, and must not remember it as its own
            // landing either.
            #[cfg(target_os = "linux")]
            WindowEvent::DroppedFile(path) => {
                rack_window_input::deliver_file_drop(&**window, path);
            }
            #[cfg(target_os = "linux")]
            WindowEvent::HoveredFile(_) | WindowEvent::HoveredFileCancelled => {}
            _ => {}
        }
        true
    }
    /// Open an editor through the X11 loop instead of a frost window, because
    /// on Wayland the plugin cannot be parented into one of those.
    ///
    /// The frame is built hidden by the loop that will own it (see `x11`); the
    /// plugin is attached to its handle here, and only a plugin that takes the
    /// editor gets a visible window, exactly as on the frost-loop path.
    #[cfg(target_os = "linux")]
    fn open_x11(
        &mut self,
        id: NodeId,
        title: &str,
        saved: Option<EditorGeometry>,
        runtime: &mut Runtime,
    ) -> Result<(), String> {
        if self.x11.is_none() {
            let pending = self.x11_starting.get_or_insert_with(x11::Service::begin);
            match pending.poll() {
                Ok(Some(service)) => {
                    self.x11 = Some(service);
                    self.x11_starting = None;
                }
                Ok(None) => return Ok(()),
                Err(error) => {
                    self.x11_starting = None;
                    return Err(error);
                }
            }
        }
        let service = self.x11.as_ref().ok_or("the X11 editor loop is gone")?;
        let pending = self
            .x11_pending
            .entry(id)
            .or_insert_with(|| service.begin_open(id, title, saved.and_then(|g| g.position)));
        let Some(opened) = pending.poll()? else {
            return Ok(());
        };
        self.x11_pending.remove(&id);
        // The frame's own scale, not the main window's: these are different
        // outputs as far as XWayland is concerned.
        let size = saved.map(|g| {
            let size = LogicalSize::new(g.size[0], g.size[1]).to_physical(opened.scale_factor);
            [size.width, size.height]
        });
        // Read the frame's state before its handle moves into the session.
        let frame = x11::Frame::new(&opened);
        let (size, resizable) = match &mut runtime.session {
            Some(session) => session.open_editor(id, opened.parent, size, opened.scale_factor),
            None => Err("Plugin instances are unavailable".to_string()),
        }
        .inspect_err(|_| {
            service.close(id);
        })?;
        service.resizable(id, resizable);
        if resizable {
            // The same once-at-open question the Windows frames put to the
            // plugin — what shape does it insist on — with the answer
            // handed to the window manager instead of a `WM_SIZING` edit:
            // the WM clamps the border drag itself (see
            // `x11::Service::aspect`).
            let shape = match &mut runtime.session {
                Some(session) => session.editor_shape(id),
                None => None,
            };
            let aspect = shape.and_then(|shape| {
                shape
                    .aspect
                    .or_else(|| {
                        // A probed ratio is a quotient; state it over a
                        // thousandth so the pair stays well inside the
                        // WM's integer arithmetic.
                        shape
                            .ratio
                            .map(|ratio| [(ratio * 1000.0).round().max(1.0) as u32, 1000])
                    })
                    .map(|[width, height]| (width as i32, height as i32))
            });
            let minimum = shape
                .and_then(|shape| shape.minimum)
                .map(|[width, height]| {
                    let floor: PhysicalSize<f64> =
                        LogicalSize::new(f64::from(width), f64::from(height))
                            .to_physical(opened.scale_factor);
                    [floor.width as i32, floor.height as i32]
                });
            service.aspect(id, aspect, minimum);
        }
        service.resize(id, size);
        service.visible(id, true);
        self.windows.insert(id, Frame::X11(frame));
        Ok(())
    }
    /// Fold the X11 loop's window events into the session, mirroring what
    /// `event` does for frost's own frames.
    #[cfg(target_os = "linux")]
    fn pump_worker(&mut self, runtime: &mut Runtime) {
        let events = match &self.x11 {
            Some(service) => service.drain_events(),
            None => return,
        };
        for event in events {
            match event {
                x11::WorkerEvent::Resized { id, size, scale } => {
                    // A hidden frame can emit configuration events before the
                    // pending reply has been attached to a plugin.
                    if !matches!(self.windows.get(&id), Some(Frame::X11(_))) {
                        continue;
                    }
                    if let Some(Frame::X11(frame)) = self.windows.get_mut(&id) {
                        frame.inner = size;
                        frame.scale = scale;
                    }
                    // On X11 the rack's size translation is the identity
                    // (`api_dimensions`), so the session's answer is the whole
                    // conversation: an adjustment comes straight back as a
                    // resize request.
                    let mut adjusted = None;
                    if let Some(session) = &mut runtime.session {
                        match session.resize_editor(id, size) {
                            Ok(answer) if answer != size => adjusted = Some(answer),
                            Ok(_) => {}
                            Err(error) => runtime.message = error,
                        }
                    }
                    if let (Some(size), Some(service)) = (adjusted, &self.x11) {
                        service.resize(id, size);
                    }
                    self.capture(runtime);
                }
                x11::WorkerEvent::Moved {
                    id,
                    position,
                    scale,
                } => {
                    if let Some(Frame::X11(frame)) = self.windows.get_mut(&id) {
                        frame.outer = Some(position);
                        frame.scale = scale;
                    }
                    self.capture(runtime);
                }
                x11::WorkerEvent::CloseRequested { id } => {
                    self.capture(runtime);
                    if runtime.busy() || runtime.session.is_none() {
                        self.dismissed.push(id);
                    } else if let Some(session) = &mut runtime.session {
                        session.close_editor(id);
                    }
                    // The frame comes down whether or not a session was there
                    // to hear about it, exactly as a frost frame does in
                    // `event`; the loop is told only after the plugin let go.
                    self.close_window(id);
                    self.forget(id);
                    runtime.persist_document();
                }
            }
        }
    }
    /// There is no second loop anywhere else, so there is nothing to pump.
    #[cfg(not(target_os = "linux"))]
    fn pump_worker(&mut self, _runtime: &mut Runtime) {}
}
fn api_size(window: &Window, size: [u32; 2]) -> PhysicalSize<u32> {
    if cfg!(target_os = "macos") {
        LogicalSize::new(size[0], size[1]).to_physical(window.scale_factor())
    } else {
        PhysicalSize::new(size[0], size[1])
    }
}
fn api_dimensions(window: &Window, size: PhysicalSize<u32>) -> [u32; 2] {
    if cfg!(target_os = "macos") {
        let s = size.to_logical::<u32>(window.scale_factor());
        [s.width, s.height]
    } else {
        [size.width, size.height]
    }
}
/// Whether editor opens are narrated to stderr. See [`trace_open`].
static TRACING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Narrate the building of one editor window, to stderr.
///
/// A plugin builds its GUI inside this call, on this thread, and a plugin that
/// stops there stops the rack with it: no window paints, no button answers, and
/// nothing on disk says what was asked for last. Timing each step tells the
/// three different things an operator then sees apart — a plugin that never came
/// back, a plugin that took seconds, and a rack that was fine at the moment it
/// looked frozen. stderr is unbuffered, so the last line survives a process that
/// has to be killed. Set `NICE_EDITOR_TRACE` to get these.
pub(crate) fn trace_open(text: &str) {
    if *TRACING.get_or_init(|| std::env::var_os("NICE_EDITOR_TRACE").is_some()) {
        eprintln!("[editor] {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::Windows;
    use crate::{routing::NodeId, runtime::Runtime};

    /// The wanting is not the window. A chain that had to build a node's instance
    /// again leaves the frame opened for the instance before it standing over
    /// nothing, and that frame comes down — but the card is still in the rack, and
    /// its new instance is asked for an editor in the same frame this one fell, so
    /// what the user opened stays open. A plugin the edit did not touch never
    /// comes here: its instance was carried into the new chain, and its window
    /// never stopped being the one attached to it.
    #[test]
    fn a_frame_taken_down_leaves_its_wanting() {
        let mut windows = Windows::default();
        windows.open(NodeId(3));
        windows.open(NodeId(7));

        windows.close_window(NodeId(3));
        assert_eq!(
            windows.wanted,
            vec![NodeId(3), NodeId(7)],
            "taking a frame down should not cancel the editor it stood for"
        );

        windows.requeue_wanted();
        assert!(
            windows.pending.contains(&NodeId(3)),
            "the editor whose frame came down should be on its way back"
        );
    }

    /// Closing an editor is a decision the next rebuild does not get to overrule,
    /// which is the other half of remembering what the user wanted: the wanting
    /// ends when the editor ends, not when a frame does.
    #[test]
    fn a_closed_editor_stays_closed_through_a_rebuild() {
        let mut windows = Windows::default();
        windows.open(NodeId(3));
        windows.open(NodeId(7));
        windows.forget(NodeId(3));
        windows.close_window(NodeId(3));
        windows.close_window(NodeId(7));

        windows.requeue_wanted();
        assert_eq!(
            windows.pending,
            vec![NodeId(7)],
            "the editor that was closed should stay out of the queue"
        );
    }

    /// The reason the X11 loop exists, witnessed end to end with a real
    /// plugin and no UI: a frame built by the loop must carry an editor the
    /// way a frost window carries one on X11 — the same `open_editor` call
    /// the pump makes, against the same session type the rack runs. The
    /// gated loop test only proves a frame can be built; this one proves a
    /// plugin takes it. `NICE_RACK_TEST_X11` and `NICE_RACK_TEST_CLAP` are
    /// both required because a machine with no X server or no plugin has
    /// nothing to witness here.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires NICE_RACK_TEST_X11=1, a live X server, and NICE_RACK_TEST_CLAP"]
    #[allow(unsafe_code)]
    fn a_shim_frame_carries_a_real_plugin_editor() {
        use crate::runtime::{Card, Route, chain};
        use std::{collections::BTreeMap, path::PathBuf};

        assert!(
            std::env::var_os("NICE_RACK_TEST_X11").is_some(),
            "Set NICE_RACK_TEST_X11=1 to run against this machine's X server"
        );
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(NodeId(2), path, entry, class, "Test plugin".into(), None).unwrap();
        // A route wide enough for the plugin both ways: this test witnesses
        // the frame, not the width transitions.
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        let (graph, bindings) = chain(&[card], route).unwrap();
        let (mut session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .expect("the test chain builds");

        let service = super::x11::Service::start().expect("the editor loop starts under XWayland");
        let opened = service
            .open(NodeId(2), "frost x11 editor test", None)
            .expect("the loop builds a frame");
        // The exact call `open_x11` makes, minus the rack around it.
        let opened_editor =
            session.open_editor(NodeId(2), opened.parent, None, opened.scale_factor);
        let result = match opened_editor {
            Ok((size, resizable)) => {
                println!("the plugin took the X11 frame: {size:?} resizable {resizable}");
                session.close_editor(NodeId(2));
                Ok(())
            }
            Err(error) => {
                println!("the plugin refused the X11 frame: {error}");
                Err(error)
            }
        };
        service.close(NodeId(2));
        service.quit();
        assert!(result.is_ok(), "the plugin refused the X11 frame");
    }

    /// The property the whole ratio lock exists for, asserted on a live
    /// frame: a rectangle the window manager imposed off the plugin's
    /// ratio — the exact size a border drag settled at on a compositor
    /// that ignores `WM_NORMAL_HINTS` — ends back on the ratio. Polls
    /// rather than peeking once because the loop may need a settle tick
    /// or two before the server itself reports the fitted geometry.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires NICE_RACK_TEST_X11=1, a live X server, and NICE_RACK_TEST_CLAP"]
    #[allow(unsafe_code)]
    fn an_imposed_off_ratio_size_ends_back_on_the_ratio() {
        use crate::runtime::{Card, Route, chain};
        use std::{collections::BTreeMap, path::PathBuf, time::Instant};
        assert!(
            std::env::var_os("NICE_RACK_TEST_X11").is_some(),
            "Set NICE_RACK_TEST_X11=1 to run against this machine's X server"
        );
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(NodeId(2), path, entry, class, "Ratio".into(), None).unwrap();
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        let (graph, bindings) = chain(&[card], route).unwrap();
        let (mut session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .unwrap();
        let service = super::x11::Service::start().unwrap();
        let opened = service.open(NodeId(2), "frost ratio lock", None).unwrap();
        let window = {
            use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
            match opened.parent.window_handle().unwrap().as_raw() {
                RawWindowHandle::Xlib(handle) => handle.window,
                raw => panic!("expected an Xlib parent, got {raw:?}"),
            }
        };
        let (size, resizable) = session
            .open_editor(NodeId(2), opened.parent, None, opened.scale_factor)
            .expect("the plugin takes the frame");
        service.resizable(NodeId(2), resizable);
        let shape = session
            .editor_shape(NodeId(2))
            .expect("the plugin names a shape");
        let [num, den] = shape.aspect.expect("the plugin names an integer pair");
        service.aspect(
            NodeId(2),
            Some((num as i32, den as i32)),
            shape.minimum.map(|[w, h]| [w as i32, h as i32]),
        );
        service.resize(NodeId(2), size);
        service.visible(NodeId(2), true);
        std::thread::sleep(std::time::Duration::from_millis(500));
        let x11 = x11_dl::xlib::Xlib::open().unwrap();
        // SAFETY: a private connection of this test, against a window this
        // test keeps alive; the out-param is a live local throughout.
        unsafe {
            let display = (x11.XOpenDisplay)(std::ptr::null());
            assert!(!display.is_null(), "no X server on $DISPLAY");
            (x11.XResizeWindow)(display, window, 1192, 476);
            (x11.XFlush)(display);
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            let (width, height) = loop {
                let mut attrs: x11_dl::xlib::XWindowAttributes = std::mem::zeroed();
                (x11.XGetWindowAttributes)(display, window, std::ptr::addr_of_mut!(attrs));
                let (width, height) = (attrs.width.max(0) as i64, attrs.height.max(0) as i64);
                let off = (width * i64::from(den) - height * i64::from(num)).abs()
                    > 2 * i64::from(num).max(i64::from(den));
                if !off || Instant::now() >= deadline {
                    break (width, height);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            (x11.XCloseDisplay)(display);
            assert!(
                (width * i64::from(den) - height * i64::from(num)).abs()
                    <= 2 * i64::from(num).max(i64::from(den)),
                "the frame never came back to {num}/{den}: settled at {width}x{height}"
            );
        }
        session.close_editor(NodeId(2));
        service.close(NodeId(2));
        service.quit();
    }

    /// The question a rack-in-a-rack asks last: does the inner rack's panel
    /// ever paint? The inner rack's body belongs to the thread that
    /// instantiated it (`body::Main`'s one-thread rule), and the platform
    /// decides which thread a panel's beats arrive on. Windows delivers them
    /// as `WM_PAINT` to the thread that owns the child HWND, and macOS
    /// delivers them to the AppKit main thread that owns the child view —
    /// in both cases the thread the body lives on, so the panel draws. X11
    /// is the odd one: baseview gives its window a thread of its own, the
    /// beats arrive there, the body declines every one of them, and the
    /// compositor shows an X window that was mapped and never drawn — a
    /// steady magenta on Mesa. This asserts the property the Linux plumbing
    /// must earn: an opened, visible nested panel ends up drawn. "Drawn"
    /// here is the window's own pixels — sampled off the plugin's child
    /// window — no longer the uniform nothing a never-drawn buffer holds.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires NICE_RACK_TEST_X11=1, a live X server, and NICE_RACK_TEST_CLAP naming Nice Rack.clap"]
    #[allow(unsafe_code)]
    fn a_nested_rack_panel_paints_its_first_frame() {
        use crate::runtime::{Card, Route, chain};
        use std::{collections::BTreeMap, path::PathBuf, time::Instant};
        assert!(
            std::env::var_os("NICE_RACK_TEST_X11").is_some(),
            "Set NICE_RACK_TEST_X11=1 to run against this machine's X server"
        );
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(NodeId(2), path, entry, class, "Nested rack".into(), None).unwrap();
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        let (graph, bindings) = chain(&[card], route).unwrap();
        let (mut session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .unwrap();
        let service = super::x11::Service::start().unwrap();
        let opened = service
            .open(NodeId(2), "frost nested rack", None)
            .expect("the loop builds a frame");
        let window = {
            use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
            match opened.parent.window_handle().unwrap().as_raw() {
                RawWindowHandle::Xlib(handle) => handle.window,
                raw => panic!("expected an Xlib parent, got {raw:?}"),
            }
        };
        session
            .open_editor(NodeId(2), opened.parent, None, opened.scale_factor)
            .expect("the nested rack takes the frame");
        service.visible(NodeId(2), true);
        // The thread the panel's body was made on; a beat reaching any other
        // thread declines, and the trace lines `NICE_EDITOR_TRACE=1` prints
        // say which thread the beats did arrive on.
        println!(
            "the rack's body stands on thread {:?}",
            std::thread::current().id()
        );
        std::thread::sleep(std::time::Duration::from_millis(500));

        // The plugin's own window is a child of the frame — baseview parents
        // it in, exactly as it does inside every other host.
        let x11 = x11_dl::xlib::Xlib::open().unwrap();
        // SAFETY: a private connection of this test, against windows this
        // test keeps alive; every out-param is a live local throughout.
        let (painted, samples) = unsafe {
            let display = (x11.XOpenDisplay)(std::ptr::null());
            assert!(!display.is_null(), "no X server on $DISPLAY");
            let mut samples: Vec<String> = Vec::new();
            let mut painted = false;
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while !painted && Instant::now() < deadline {
                let mut root: x11_dl::xlib::Window = 0;
                let mut parent: x11_dl::xlib::Window = 0;
                let mut kids: *mut x11_dl::xlib::Window = std::ptr::null_mut();
                let mut n_kids: u32 = 0;
                assert_ne!(
                    (x11.XQueryTree)(
                        display,
                        window,
                        &mut root,
                        &mut parent,
                        &mut kids,
                        &mut n_kids
                    ),
                    0,
                    "the frame has no place in the tree"
                );
                let children = if kids.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(kids, n_kids as usize)
                };
                samples.clear();
                for child in children {
                    let mut attrs: x11_dl::xlib::XWindowAttributes = std::mem::zeroed();
                    (x11.XGetWindowAttributes)(display, *child, std::ptr::addr_of_mut!(attrs));
                    if attrs.map_state != x11_dl::xlib::IsViewable
                        || attrs.width < 8
                        || attrs.height < 8
                    {
                        samples.push(format!(
                            "child {child:#x}: {}x{} map {}",
                            attrs.width, attrs.height, attrs.map_state
                        ));
                        continue;
                    }
                    let side = 24u32;
                    let img = (x11.XGetImage)(
                        display,
                        *child,
                        (attrs.width as u32 / 2).saturating_sub(side / 2) as i32,
                        (attrs.height as u32 / 2).saturating_sub(side / 2) as i32,
                        side,
                        side,
                        !0,
                        x11_dl::xlib::ZPixmap,
                    );
                    if img.is_null() {
                        samples.push(format!("child {child:#x}: no pixels"));
                        continue;
                    }
                    let mut colors = std::collections::HashSet::new();
                    let mut sum = (0u64, 0u64, 0u64);
                    for y in 0..side {
                        for x in 0..side {
                            let pixel = (x11.XGetPixel)(img, x as i32, y as i32);
                            colors.insert((
                                (pixel >> 16) & 0xff,
                                (pixel >> 8) & 0xff,
                                pixel & 0xff,
                            ));
                            sum.0 += (pixel >> 16) & 0xff;
                            sum.1 += (pixel >> 8) & 0xff;
                            sum.2 += pixel & 0xff;
                        }
                    }
                    let n = u64::from(side * side);
                    samples.push(format!(
                        "child {child:#x}: {}x{} {} distinct colour(s), mean ({:02x},{:02x},{:02x})",
                        attrs.width,
                        attrs.height,
                        colors.len(),
                        sum.0 / n,
                        sum.1 / n,
                        sum.2 / n
                    ));
                    (x11.XDestroyImage)(img);
                    // One colour is the whole canvas: the panel never
                    // answered a beat. A drawn rack shows more than that —
                    // rows, meters, the wire canvas — and the engine's own
                    // uniform clear is a different uniform than an
                    // untouched buffer, which is what the mean tells.
                    painted |= colors.len() > 1;
                }
                if !kids.is_null() {
                    (x11.XFree)(kids as *mut _);
                }
                if !painted {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
            (x11.XCloseDisplay)(display);
            (painted, samples)
        };
        for line in &samples {
            println!("the nested panel shows: {line}");
        }
        // A refused file drop is the one panel failure no log ever shows —
        // the shell just draws its no-drop cursor — so an operator can keep
        // this window standing with `NICE_RACK_TEST_HOLD_MS` and drag at it
        // while the editor trace watches.
        if let Some(ms) = std::env::var_os("NICE_RACK_TEST_HOLD_MS") {
            let ms: u64 = ms.to_string_lossy().parse().unwrap_or(0);
            println!("holding the nested panel open for {ms} ms — drag and watch stderr");
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        session.close_editor(NodeId(2));
        service.close(NodeId(2));
        service.quit();
        assert!(
            painted,
            "the nested rack's panel never painted: {:?}",
            samples.first()
        );
    }

    /// The second half of the same scene: under Xwayland the compositor hands
    /// a file drop to the editor's *frame*, and the plugin's child beneath —
    /// however diligently it registered `XdndAware` — never hears of it, so a
    /// rack opened inside a rack silently refused every file dropped on it.
    /// The rack's answer is to replay the drop onto the child over the wire
    /// ([`rack_window_input::deliver_file_drop_to_x11_frame`]); this test is
    /// that answer proven end to end, and it is the only door through which a
    /// nested panel learns a file has landed.
    ///
    /// It asks the question where no human is needed: the panel's verdict is
    /// not read from pixels or from the relay's own word — the relay's
    /// `XdndFinished` only says the panel took the bytes — but from the
    /// nested rack's saved document, which gains the dropped plugin's path
    /// once its canvas has had the file. Every state read travels the body
    /// handoff to the thread the nested rack stands on, so a rack too busy or
    /// too dead to answer says so rather than corrupting anything.
    ///
    /// `NICE_RACK_TEST_DROP_CLAP` names the file to drop; the default is the
    /// sibling `Nice Eq.clap` beside `NICE_RACK_TEST_CLAP`, which exists in
    /// every bundled set and differs from the nested rack itself, so its
    /// first appearance in the document can only be the drop.
    #[test]
    #[allow(unsafe_code)]
    #[ignore = "opens a real window on this machine's X server and a real file drop"]
    fn a_file_dropped_on_a_nested_panel_lands_in_its_rack() {
        use crate::runtime::{Card, Route, chain};
        use std::{collections::BTreeMap, path::PathBuf, time::Instant};
        assert!(
            std::env::var_os("NICE_RACK_TEST_X11").is_some(),
            "Set NICE_RACK_TEST_X11=1 to run against this machine's X server"
        );
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        let bundled = path
            .parent()
            .expect("the test plugin has a directory")
            .to_path_buf();
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(NodeId(2), path, entry, class, "Nested rack".into(), None).unwrap();
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        let (graph, bindings) = chain(&[card], route).unwrap();
        let (mut session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .unwrap();
        let service = super::x11::Service::start().unwrap();
        let opened = service
            .open(NodeId(2), "frost nested rack", None)
            .expect("the loop builds a frame");
        let window = {
            use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
            match opened.parent.window_handle().unwrap().as_raw() {
                RawWindowHandle::Xlib(handle) => handle.window,
                raw => panic!("expected an Xlib parent, got {raw:?}"),
            }
        };
        session
            .open_editor(NodeId(2), opened.parent, None, opened.scale_factor)
            .expect("the nested rack takes the frame");
        service.visible(NodeId(2), true);
        // The panel needs a beat to build its window and another to map it;
        // the paint test proves both land well inside half a second.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let dropped = std::env::var_os("NICE_RACK_TEST_DROP_CLAP").map_or_else(
            || {
                let mut default = bundled.clone();
                default.push("Nice Eq.clap");
                default
            },
            PathBuf::from,
        );
        println!("dropping {} onto the nested panel", dropped.display());
        let needle = dropped.to_string_lossy().into_owned().into_bytes();
        let holds = |states: &BTreeMap<NodeId, Vec<u8>>| {
            states
                .get(&NodeId(2))
                .is_some_and(|state| state.windows(needle.len()).any(|w| w == needle))
        };
        // The document before the drop is the control: an empty nested rack
        // names no plugins, so if the name is already there the test itself
        // is broken, and it is better to say so than to pass for nothing.
        let before = session
            .save_states()
            .expect("the nested rack answers state while its editor stands");
        assert!(
            !holds(&before),
            "the nested rack's document already names {}; the drop proves nothing",
            dropped.display()
        );
        // The drop the compositor would have delivered: the frame is the
        // window the relay is handed, and the relay finds the panel beneath
        // it exactly as the desktop never could.
        assert!(
            rack_window_input::deliver_file_drop_to_x11_frame(
                u32::try_from(window).expect("X11 ids fit in 32 bits"),
                &dropped
            ),
            "the frame had no panel to speak to"
        );
        // The insert is the panel's own next frame's work, and the state read
        // must wait for it; the relay's word cannot, because the panel is
        // entitled to answer `XdndFinished` before its canvas has acted.
        let mut landed = false;
        let mut reads = 0u32;
        let deadline = Instant::now() + std::time::Duration::from_secs(15);
        while !landed && Instant::now() < deadline {
            if let Ok(states) = session.save_states() {
                reads += 1;
                landed = holds(&states);
            }
            if !landed {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        session.close_editor(NodeId(2));
        service.close(NodeId(2));
        service.quit();
        assert!(
            landed,
            "the relayed drop never reached the nested rack: after {reads} state read(s) \
             its document still does not name {}",
            dropped.display()
        );
    }

    /// The same question the test above asks on X11, asked here on Windows,
    /// where the frame comes out of this loop: an operator opened an editor and
    /// the whole rack went quiet — no window painted, no button answered — and
    /// nothing on disk said what had been asked for last.
    ///
    /// It walks the road the rack walks: a hidden frame from `create_window`,
    /// the same `open_editor`, then `Windows::service` and the session's own
    /// servicing out of `about_to_wait`, which is where the rack builds the
    /// frame at all. What is left out is frost's frame loop, so a thread that
    /// stops in here has stopped in the plugin: nothing between this and the
    /// plugin is the engine's.
    ///
    /// `NICE_RACK_TEST_CLAP` names the `.clap` to load. Every pass is announced
    /// on stderr before it starts, so a run that never comes back names the pass
    /// it stopped on, and a stop inside `service` is a stop inside `open_editor`.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP and a desktop to open a window on"]
    #[allow(unsafe_code)]
    fn a_real_plugin_editor_does_not_wedge_the_window_thread() {
        use crate::runtime::{Card, Route, chain};
        use std::{
            collections::BTreeMap,
            path::PathBuf,
            time::{Duration, Instant},
        };
        use winit::application::ApplicationHandler;
        use winit::event_loop::{ActiveEventLoop, ControlFlow};
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP")
                .expect("Set NICE_RACK_TEST_CLAP to the .clap to open an editor for"),
        );
        // SAFETY: explicit test opt-in to a plugin this machine named.
        let entry = unsafe { nice_clap_host::Entry::load(&path) }.unwrap();
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the plugin named by NICE_RACK_TEST_CLAP has no entry")
            .id
            .clone();
        let card = Card::new(NodeId(2), path, entry, class, "Probe plugin".into(), None).unwrap();
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        let cards = vec![card];
        let (graph, bindings) = chain(&cards, route).unwrap();
        let (session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .expect("the probe chain builds");

        struct Probe {
            windows: Windows,
            runtime: Runtime,
            passes: u32,
        }
        impl ApplicationHandler for Probe {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                event_loop.set_control_flow(ControlFlow::Poll);
            }
            fn window_event(
                &mut self,
                _event_loop: &ActiveEventLoop,
                window_id: winit::window::WindowId,
                event: winit::event::WindowEvent,
            ) {
                self.windows.event(window_id, &event, &mut self.runtime);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.passes += 1;
                if self.passes < 4 || self.passes.is_multiple_of(2000) {
                    eprintln!(
                        "[probe] pass {}: busy {} cards {} pending {:?} wanted {:?} windows {}",
                        self.passes,
                        self.runtime.busy(),
                        self.runtime.cards.len(),
                        self.windows.pending,
                        self.windows.wanted,
                        self.windows.windows.len(),
                    );
                }
                self.windows.service(event_loop, &mut self.runtime);
                if let Some(session) = &mut self.runtime.session {
                    // The editor's own servicing, which is the part of
                    // `Runtime::tick` an open editor leans on. The rest of the
                    // tick builds chains and opens devices, which is neither on
                    // trial here nor something to do to this machine from a test.
                    let _ = session.service();
                }
            }
        }

        let mut runtime = Runtime::new(crate::Settings::default());
        runtime.cards = cards;
        runtime.session = Some(session);
        // The chain this probe stands in for is already up: `Runtime::new` starts
        // with the action that would put it there, and `busy()` reads that as a
        // chain still on its way — which is the one state in which the rack will
        // not build an editor for anything.
        runtime.chain_is_up();
        let mut windows = Windows::default();
        // The editor button's own call: the queue is what the pass below works off.
        windows.open(NodeId(2));
        let mut probe = Probe {
            windows,
            runtime,
            passes: 0,
        };

        // The harness runs this on a worker thread, and winit warns — loudly, by
        // panicking — about an event loop off the main thread. The hazard it
        // warns of is Cocoa's, and Windows takes it quietly; what is being
        // witnessed here is the plugin, not the loop's apartment.
        let mut event_loop = winit::event_loop::EventLoop::builder()
            .with_any_thread(true)
            .build()
            .unwrap();
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(6) {
            event_loop.pump_app_events(Some(Duration::from_millis(20)), &mut probe);
        }
        eprintln!("[probe] open survived: {} passes", probe.passes);
        assert!(
            probe.passes > 10,
            "the loop ran only {} passes",
            probe.passes
        );
        assert!(
            probe.windows.windows.contains_key(&NodeId(2)),
            "six seconds of service built no editor window"
        );
        assert!(
            probe
                .runtime
                .session
                .as_ref()
                .is_some_and(|session| session.has_editor(NodeId(2))),
            "the window stands over an instance with no editor"
        );

        // Closing is the other half of the walk: the editor's windows come down
        // between the plugin's `hide` and its `destroy`, and a frame still in
        // flight at that moment is a plugin drawing into a handle that is gone.
        if let Some(session) = &mut probe.runtime.session {
            session.close_editor(NodeId(2));
        }
        eprintln!("[probe] editor closed");
        let closed = Instant::now();
        while closed.elapsed() < Duration::from_secs(1) {
            event_loop.pump_app_events(Some(Duration::from_millis(20)), &mut probe);
        }
        eprintln!("[probe] closed survived: {} passes", probe.passes);
    }

    /// One editor open is not the workload, and measuring it as if it were is
    /// how the lag survived this long.
    ///
    /// Every editor's frames are clocked by a message posted every 15 ms (see
    /// `start_editor_frame_pump`), posted messages never coalesce, and every one
    /// of them is answered on the thread that also moves the windows — so N
    /// editors is N × 66 frames a second for one thread. What one pass of that
    /// thread's loop costs is therefore exactly how long a window drag, a click,
    /// or a knob is allowed to stall: the thread cannot answer a message in the
    /// middle of a pass.
    ///
    /// Measured on this machine with four of our own plugins open, one pass cost
    /// 1.9 s. The cause was not the number of frames: it was that the host draws
    /// its window on one graphics API and the plugin editors pick another per
    /// window, so every frame of every window is a device-context switch inside
    /// one thread. Pinning the whole process to one API took the same pass from
    /// 261 ms to 0.1 ms with two editors.
    ///
    /// Opens an editor for every plugin named in `NICE_RACK_TEST_CLAPS`
    /// (`;`-separated), pumps six seconds to let them all come up, then measures
    /// three seconds of steady state. Every steady pass must fit in
    /// [`PASS_BUDGET_MS`]; the opening pass is reported, not asserted, because
    /// building a GPU device is allowed to be slow once.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAPS and a desktop to open windows on"]
    #[allow(unsafe_code)]
    fn many_plugin_editors_do_not_drown_the_window_thread() {
        const PASS_BUDGET_MS: f64 = 33.0;

        // The line the rack's own `main` writes before anything else runs, so
        // that what this measures is the policy the product actually runs under
        // rather than an accident of which window was created first.
        frost::pin_gpu_backend();

        use crate::runtime::{Card, Route, chain};
        use std::{
            collections::BTreeMap,
            path::PathBuf,
            time::{Duration, Instant},
        };
        use winit::application::ApplicationHandler;
        use winit::event_loop::{ActiveEventLoop, ControlFlow};
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        /// The `n`th of a thousand parts of the samples, so `percentile(.., 0.95)`
        /// is the pass ninety-five percent of passes beat.
        fn percentile(samples: &mut [f64], part: f64) -> f64 {
            if samples.is_empty() {
                return 0.0;
            }
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let index = ((samples.len() - 1) as f64 * part).round() as usize;
            samples[index]
        }

        let paths: Vec<PathBuf> = std::env::var_os("NICE_RACK_TEST_CLAPS")
            .expect("Set NICE_RACK_TEST_CLAPS to `;`-separated .clap paths")
            .to_string_lossy()
            .split(';')
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect();
        assert!(!paths.is_empty(), "NICE_RACK_TEST_CLAPS named no plugin");

        let mut cards = Vec::new();
        let mut ids = Vec::new();
        for (nth, path) in paths.iter().enumerate() {
            let id = NodeId(nth as u64 + 2);
            // SAFETY: explicit test opt-in to the plugins this machine named.
            let entry = unsafe { nice_clap_host::Entry::load(path) }.unwrap();
            let class = entry
                .descriptors()
                .unwrap()
                .first()
                .unwrap_or_else(|| panic!("{} has no entry", path.display()))
                .id
                .clone();
            cards.push(
                Card::new(id, path.clone(), entry, class, format!("Probe {nth}"), None).unwrap(),
            );
            ids.push(id);
        }
        let route = Route {
            input: crate::routing::Channels::Stereo,
            input_rate: None,
            output: crate::routing::Channels::Stereo,
            output_rate: None,
        };
        // Every plugin this machine names, in one serial chain, is an arrangement
        // no rack would ever be offered on screen: this repository's own bundles
        // disagree about width in the middle of it, since Nice Echo answers with
        // one channel and Nice Pi-Fase wants two, and Nice NAM takes one and
        // answers with two. So the probe asks the question a drop asks rather than
        // the plain one, and a chain of everything seated wears the folds its
        // widths ask for exactly as a dropped card would. What this test is
        // measuring is the editors, and a refusal three plugins in was never its
        // subject.
        let (cards, folds) = match crate::runtime::seat(cards, route) {
            Ok(seated) => seated,
            Err(error) => panic!(
                "the probe chain of {} plugins cannot be seated: {error}",
                paths.len()
            ),
        };
        assert!(
            !folds.iter().any(|fold| fold.card == cards[0].id),
            "the head of a chain drinks what the rack's own jack hands it, which is a place the rack folds without being asked"
        );
        let (graph, bindings) = chain(&cards, route).expect("a chain the drop seated builds");
        let (session, _audio) = nice_clap_host::LiveSession::prepare(
            &graph,
            &bindings,
            48000.0,
            1024,
            &BTreeMap::new(),
        )
        .expect("the probe chain builds");

        struct Probe {
            windows: Windows,
            runtime: Runtime,
            /// Wall time between one `about_to_wait` and the next: how long the
            /// thread was busy with something else before it could look at a new
            /// message again. A plugin's frames are answered inside the pump, in
            /// baseview's window proc, woken by the tick the pump thread posts —
            /// so that cost shows up here and nowhere in the splits below, and
            /// this is the span a window drag is actually waiting on.
            gaps: Vec<f64>,
            /// The part of that span this thread spent on purpose: building and
            /// ticking editor windows, and serving the CLAP main thread. What is
            /// left over is message handling and presents.
            host: Vec<f64>,
            clap: Vec<f64>,
            /// The work of one `about_to_wait`, `host` and `clap` added.
            passes: Vec<f64>,
            /// Running maxima rather than recomputed folds: a probe that folds
            /// its own samples on every pass is quadratic in the pass count, and
            /// a thread doing fifteen thousand passes a second turns that into a
            /// run that looks hung.
            worst_gap: f64,
            worst: f64,
            last: Option<Instant>,
        }
        impl Probe {
            fn record(&mut self, total: f64, host: f64, clap: f64) {
                self.passes.push(total);
                self.host.push(host);
                self.clap.push(clap);
                self.worst = self.worst.max(total);
            }
            /// The worst pass of what has been measured since the last reset.
            fn worst(&self) -> f64 {
                self.worst
            }
            fn reset(&mut self) {
                self.gaps.clear();
                self.host.clear();
                self.clap.clear();
                self.passes.clear();
                self.worst_gap = 0.0;
                self.worst = 0.0;
                self.last = None;
            }
        }
        impl ApplicationHandler for Probe {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                event_loop.set_control_flow(ControlFlow::Poll);
            }
            fn window_event(
                &mut self,
                _event_loop: &ActiveEventLoop,
                window_id: winit::window::WindowId,
                event: winit::event::WindowEvent,
            ) {
                self.windows.event(window_id, &event, &mut self.runtime);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                let now = Instant::now();
                if let Some(previous) = self.last {
                    let gap = (now - previous).as_secs_f64() * 1000.0;
                    self.gaps.push(gap);
                    self.worst_gap = self.worst_gap.max(gap);
                }
                self.last = Some(now);
                let begun = Instant::now();
                self.windows.service(event_loop, &mut self.runtime);
                let host = begun.elapsed().as_secs_f64() * 1000.0;
                let begun = Instant::now();
                if let Some(session) = &mut self.runtime.session {
                    let _ = session.service();
                }
                let clap = begun.elapsed().as_secs_f64() * 1000.0;
                self.record(host + clap, host, clap);
            }
        }

        let mut runtime = Runtime::new(crate::Settings::default());
        runtime.cards = cards;
        runtime.session = Some(session);
        runtime.chain_is_up();
        let mut windows = Windows::default();
        for &id in &ids {
            windows.open(id);
        }
        let mut probe = Probe {
            windows,
            runtime,
            gaps: Vec::new(),
            host: Vec::new(),
            clap: Vec::new(),
            passes: Vec::new(),
            worst_gap: 0.0,
            worst: 0.0,
            last: None,
        };

        let mut event_loop = winit::event_loop::EventLoop::builder()
            .with_any_thread(true)
            .build()
            .unwrap();
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(6) {
            event_loop.pump_app_events(Some(Duration::from_millis(5)), &mut probe);
        }
        eprintln!(
            "[probe] {} editors standing after 6 s: worst gap {:.1} ms, worst work {:.1} ms",
            probe.windows.windows.len(),
            probe.worst_gap,
            probe.worst(),
        );

        // Steady state: every editor is up, nothing is being built. This is the
        // part of the run an operator is living in while they drag a window.
        probe.reset();
        let begun = Instant::now();
        let mut second = 1;
        let mut seen = 0;
        // Stop at the gap that is the runaway signature — a queue of frame
        // requests growing faster than the loop can drain it, which is a gap of
        // seconds, not milliseconds — and never run longer than twenty seconds.
        // Bailing at the first pass over budget instead measures forty
        // milliseconds of a three second run and reports it as steady, which is
        // how a late frame and a wedged thread read the same.
        const RUNAWAY_MS: f64 = 2_000.0;
        while begun.elapsed() < Duration::from_secs(3) {
            event_loop.pump_app_events(Some(Duration::from_millis(5)), &mut probe);
            if probe.worst_gap >= RUNAWAY_MS || begun.elapsed() > Duration::from_secs(20) {
                break;
            }
            if begun.elapsed().as_secs() >= second {
                eprintln!(
                    "[probe] steady second {second}: {} loop iterations, worst gap {:.1} ms",
                    probe.gaps.len() - seen,
                    probe.worst_gap,
                );
                seen = probe.gaps.len();
                second += 1;
            }
        }
        let seconds = begun.elapsed().as_secs_f64();
        let editors = probe.windows.windows.len();
        let samples = probe.gaps.len();
        let rate = samples as f64 / seconds;
        let (mut gaps, mut host, mut clap) = (probe.gaps, probe.host, probe.clap);
        let p50 = percentile(&mut gaps, 0.50);
        let p95 = percentile(&mut gaps, 0.95);
        let max = percentile(&mut gaps, 1.0);
        eprintln!(
            "[probe] {editors} editors steady: {samples} loop iterations in {seconds:.1} s \
             ({rate:.0}/s), gap p50 {p50:.2} p95 {p95:.2} max {max:.2} ms; work at p95 \
             {:.2} ms in the editors, {:.2} ms in the CLAP main thread",
            percentile(&mut host, 0.95),
            percentile(&mut clap, 0.95),
        );

        assert_eq!(
            editors,
            ids.len(),
            "only {editors} of {} editors were standing after six seconds of service",
            ids.len()
        );
        assert!(
            p95 < PASS_BUDGET_MS,
            "{editors} editors open: ninety-five percent of loop iterations took over \
             {p95:.1} ms and the worst took {max:.1} ms, against a {PASS_BUDGET_MS} ms budget. \
             Between one iteration and the next this thread cannot answer a message, so that \
             gap is the drag, the click and the knob. {samples} iterations were measured at \
             {rate:.0} a second, so it is not one unlucky frame.",
        );
    }

    /// Quitting is the one interruption after which nothing is asked for again:
    /// the rack is not coming back with a chain to build, and the editors still
    /// waiting for one are gone along with the instances that had them.
    #[test]
    fn quitting_the_rack_promises_nothing_back() {
        let mut windows = Windows::default();
        let mut runtime = Runtime::new(crate::Settings::default());
        runtime.closing = true;
        windows.open(NodeId(3));
        windows.dismissed.push(NodeId(3));

        windows.close(&mut runtime);
        assert!(
            windows.wanted.is_empty(),
            "a rack that is closing left an editor queued for a session that will not exist"
        );
        assert!(
            windows.dismissed.is_empty(),
            "a rack that is closing left an editor waiting for a session to close it"
        );
    }

    /// The beat dispatches in the order the DSP runs its chain, so a panel
    /// paints after every panel upstream of it and the per-card times read
    /// like the chain's own timing strip. A frame the plan does not name —
    /// one whose card left the roster but whose frame still stands, say —
    /// is not skipped, only put last.
    #[test]
    fn the_beat_follows_the_plan_and_sweeps_the_strays() {
        use super::target_order;
        use std::collections::BTreeSet;
        let open: BTreeSet<NodeId> = [NodeId(1), NodeId(2), NodeId(3), NodeId(9)]
            .into_iter()
            .collect();
        assert_eq!(
            target_order(&[NodeId(3), NodeId(1), NodeId(2)], &open),
            vec![NodeId(3), NodeId(1), NodeId(2), NodeId(9)],
            "the plan first, in its own order, and the stray frame behind it"
        );
        assert_eq!(
            target_order(&[NodeId(1), NodeId(2), NodeId(3)], &open),
            vec![NodeId(1), NodeId(2), NodeId(3), NodeId(9)]
        );
        // A plan naming a card with no frame simply names nobody: every
        // open frame is then a stray, visited in id order. An empty plan
        // over empty frames visits nobody at all.
        assert_eq!(
            target_order(&[NodeId(4)], &open),
            vec![NodeId(1), NodeId(2), NodeId(3), NodeId(9)]
        );
        assert_eq!(target_order(&[], &BTreeSet::new()), Vec::<NodeId>::new());
    }

    /// The ledger arithmetic on its own, with no window and no display to
    /// wait on: the first paint *is* the average, later ones pull it a tenth
    /// of the way, the peak and the accumulation remember every frame, and
    /// `poke`'s clock reads are the only thing feeding any of it.
    #[test]
    fn the_first_paint_is_the_average_and_later_ones_pull_it_toward_themselves() {
        use super::Paint;
        let mut paint = Paint::default();
        paint.observe(1.0);
        assert_eq!(paint.frames, 1);
        assert_eq!(paint.average_ms, 1.0, "the first paint starts the mean");
        assert_eq!(paint.peak_ms, 1.0);
        assert_eq!(paint.total_ms, 1.0);
        paint.observe(3.0);
        assert!((paint.average_ms - 1.2).abs() < 1e-12);
        assert_eq!(paint.peak_ms, 3.0, "a worst frame is never forgotten");
        assert_eq!(paint.total_ms, 4.0);
        assert_eq!(paint.frames, 2);
    }
    /// The stand-in clause: a panel that has answered the arrangement once is
    /// never measured by the dispatch's wall clock again — a silent frame
    /// from it means a child handle mid-recreation, and the wall clock there
    /// carries the panel thread's wake-up and the swap chain's waits, which
    /// is how a first-open churn fed multi-millisecond "paints" to a panel
    /// whose real work was 0.4 ms. A panel that has never answered is one
    /// built before the arrangement, and the wall clock is all it can say.
    #[test]
    fn a_panel_that_knows_the_contract_is_never_measured_by_the_stand_in() {
        use super::{Sample, paint_sample};
        assert_eq!(
            paint_sample(false, Some(443), 12.0),
            Sample::Reported(0.443),
            "the panel's own number outranks everything"
        );
        assert_eq!(
            paint_sample(true, Some(443), 12.0),
            Sample::Reported(0.443),
            "and answers from a recreated handle read the same as any other"
        );
        assert_eq!(
            paint_sample(true, None, 12.0),
            Sample::Silence,
            "mid-churn silence from a known panel is no news, not expensive news"
        );
        assert_eq!(
            paint_sample(false, None, 12.0),
            Sample::Wall(12.0),
            "a panel built before the arrangement is still measured somehow"
        );
    }
    /// The museum clause: a mean nobody is feeding must leave the bar,
    /// not stand there as news — the frozen first-open average wearing
    /// an idle card's amber for minutes is the lie this retires.
    #[test]
    fn a_rest_from_pokes_fades_the_mean_instead_of_lying() {
        use super::Paint;
        use std::time::Duration;
        let mut paint = Paint::default();
        paint.observe(8.0);
        let seen = paint.seen.unwrap();
        assert!((paint.aged(seen) - 8.0).abs() < 1e-9, "no rest, no fade");
        let half = paint.aged(seen + Duration::from_millis(500));
        assert!((half - 4.0).abs() < 1e-9, "one half-life halves the news");
        assert!(
            paint.aged(seen + Duration::from_secs(8)) < 0.01,
            "silence goes dark"
        );
        assert_eq!(paint.peak_ms, 8.0, "the tooltip's history stays kept");
    }
}
