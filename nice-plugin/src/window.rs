//! One renderer/window lifecycle for the entire plugin family.
use crate::editor::{Factory, PanelThread, WindowConfig, WindowState};
use baseview::{EventStatus, HandlerError, WindowContext, WindowHandler};
use frost::embedded::{Embedded, EmbeddedConfig, FrameError};
use nice_common::WindowGeom;
use nice_common::chord::{Chord, Chords};
use nice_plug::context::gui::GuiContext;
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

pub(crate) struct PluginWindow<U: frost::Process + 'static> {
    window: WindowContext,

    frame: FrameDriver<U>,
    state: Arc<dyn WindowState>,
    standalone: bool,

    /// What the event stream has said about the keys the undo chord is made of,
    /// and the box its answers land in for the panel to run next frame. Both
    /// belong to this window: `Chords` because a second instance of the same
    /// plugin must not undo the first one's work, and the reader because a window
    /// that goes away unfocused will not say which keys it was holding.
    chord: Cell<Chord>,
    chords: Arc<Chords>,

    /// Last geometry successfully written; size changes persist on every OS.
    geom_saved: Cell<Option<WindowGeom>>,
    /// The geometry the persist path last saw, and when it last wrote:
    /// a size still changing mid-drag throttles the disk to one write per
    /// quarter second, while the same size seen twice means the window has
    /// come to rest and is written at once.
    geom_pending: Cell<Option<WindowGeom>>,
    persisted_at: Cell<Option<std::time::Instant>>,

    /// Windows only: this window's own retrace clock, kept alive for the
    /// window's life — see [`FrameClock`]. Nothing reads it; its Drop is the
    /// use, stopping the thread when the window goes.
    #[cfg(windows)]
    #[allow(dead_code)]
    frame_clock: Option<FrameClock>,
    /// Windows only: whether the frame clock posts this window's redraws.
    /// When it does, `draw` must not re-arm the next frame itself: that
    /// request arrives before this one can be seen, and the clock already
    /// makes one per retrace.
    #[cfg(windows)]
    retrace_paced: bool,
    /// Windows only: whether the host above this window has stamped it
    /// [`nice_common::frame::host_paces`], claiming this panel's paint for
    /// its own beat. Latched on the first `draw` that sees the mark — the
    /// stamp can land a frame late if the panel paints before its host gets
    /// the child in hand — and read at the end of every draw: a host-paced
    /// panel must not ask baseview for the next frame, because the host's
    /// poke is delivering it, and doing both is the two-clocks fight the
    /// arrangement exists to end. A panel in a host that stamps nothing —
    /// every third-party DAW — stays false forever and keeps asking, as it
    /// did before the arrangement existed.
    #[cfg(windows)]
    host_paced: Cell<bool>,
    /// Linux only: this window's own beat, kept alive for the window's
    /// life — see [`PollClock`]. Nothing reads it; its Drop is the use,
    /// stopping the thread when the window goes.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[allow(dead_code)]
    poll_clock: Option<PollClock>,
    /// Linux only: frames painted, and the count the beat had seen at its
    /// last visit — the pair answers, each beat, whether the platform's
    /// present clock turned since the beat before
    /// (see [`PluginWindow::poll`]).
    #[cfg(all(unix, not(target_os = "macos")))]
    paints: std::cell::Cell<u64>,
    #[cfg(all(unix, not(target_os = "macos")))]
    poll_mark: std::cell::Cell<u64>,
    /// Linux only: the aspect ratio this window's `WM_NORMAL_HINTS` last
    /// carried, so the per-frame glance at
    /// [`PluginWindow::update_x11_drag_lock`] reaches the server only when
    /// the wanted ratio differs from the written one — a property write is
    /// a window write, and unchanged words do not earn one. macOS compares
    /// before it sets for the same reason (see
    /// [`macos_metal_view::set_drag_aspect`]).
    #[cfg(target_os = "linux")]
    aspect_written: Cell<Option<(i32, i32)>>,
    /// The title suffix last stamped onto this window, so the per-frame
    /// glance at `WindowState::title_suffix` only reaches the platform when
    /// the name actually changed — and only names that landed are recorded,
    /// so a failed rename asks again next frame (see
    /// [`PluginWindow::sync_title`]).
    title_applied: std::cell::RefCell<Option<String>>,
    /// Hosted Windows and macOS only: the caption last offered to whoever
    /// built the window above this one (see [`PluginWindow::sync_title`] and
    /// [`nice_common::frame::offer_title`]). An offer is a window write, so it is made only
    /// when the words change. The field is not gated because its only reader,
    /// [`PluginWindow::sync_title`], is not either: elsewhere
    /// [`caption_target`] answers `None` and the field simply stays `None`.
    title_offered: std::cell::RefCell<Option<String>>,
    /// Hosted Windows only: whether this window has been marked
    /// [`nice_common::frame::claim_keys`] as the keyboard's home (see
    /// [`PluginWindow::sync_keys`]). A claim is a window write like an offer
    /// is, but needs no restating: it lands once, or it failed for the plain
    /// reason that there was no window yet, and `draw` tries again.
    #[cfg(windows)]
    keys_claimed: Cell<bool>,
}

struct Engine<U: frost::Process + 'static> {
    /// The instance that the surface, adapter, and device were all made
    /// from. wgpu 30 scopes resource ids to their instance's registry, so
    /// a surface-lost repair MUST re-create the surface on this very
    /// instance — a fresh one would make every stored id cross registries.
    instance: wgpu::Instance,
    /// Owns the `wgpu::Surface` internally; resize handled by `Embedded`.
    /// A *lost* surface is detected via `Embedded::surface_lost()` and
    /// repaired with `replace_surface(fresh, format)`.
    embedded: Embedded<U>,
    format: wgpu::TextureFormat,
    /// The window's scale factor, as the last resize reported it: the
    /// size pump gets physical pixels and no scale, and answers with
    /// `Embedded::resize`, which asks for both.
    scale: f64,
    /// The window this engine's surface was built on, as an integer
    /// HWND, when a size pump is armed on it: `Engine::drop` — which runs
    /// the moment the device-loss path replaces the engine — disarms
    /// there, because the pump's context is this engine's own address
    /// and outliving the detach would be a dangling one.
    #[cfg(windows)]
    pump_hwnd: Option<isize>,
    /// The last client size the size pump drew and presented. The `WM_SIZE`
    /// that reports that rectangle finds `resized()` with this equal to
    /// the size it carries: the frame that message exists to paint is
    /// already on screen, and a synchronous repaint there would draw the
    /// same pixels a second time.
    #[cfg(windows)]
    pumped: Option<(u32, u32)>,
}

impl<U: frost::Process + 'static> Drop for Engine<U> {
    fn drop(&mut self) {
        // The pump's context is `*mut Engine` — disarm before this
        // engine's memory goes, on every path that ends the engine:
        // teardown, and the device-lost rebuild that swaps in a new one.
        #[cfg(windows)]
        if let Some(hwnd) = self.pump_hwnd {
            frost::embedded::detach_size_pump(hwnd);
        }
    }
}

/// The HWND of a baseview window, for the size-pump calls, which name a
/// window by handle rather than by a handle-holding trait this crate
/// does not import everywhere.
#[cfg(windows)]
fn pump_target(window: &WindowContext) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    // The temporary `PlatformHandle` lives to the end of the statement,
    // and `as_raw` copies the handle out of it.
    window
        .platform_handle()
        .window_handle()
        .ok()
        .and_then(|handle| match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        })
}

/// The window the caption arrangement speaks through, as the integer
/// [`nice_common::frame`] answers to: the editor's own child window on
/// Windows (its `HWND`), the editor's own view on macOS (its `NSView` — a
/// hosted editor there has no window of its own, only a view), and nothing
/// where the crate has no door.
#[cfg(windows)]
fn caption_target(window: &WindowContext) -> Option<isize> {
    pump_target(window)
}

/// See the Windows arm for what this answers.
#[cfg(target_os = "macos")]
fn caption_target(window: &WindowContext) -> Option<isize> {
    macos_metal_view::view_handle(window)
}

/// See the Windows arm for what this answers.
#[cfg(not(any(windows, target_os = "macos")))]
fn caption_target(_window: &WindowContext) -> Option<isize> {
    None
}

/// Rename the platform window. Each desktop platform has its own door:
/// Win32 takes the HWND, AppKit renames the `NSView`'s window on the main
/// thread (which is the `draw` thread on macOS), and X11 addresses the
/// window id over a fresh connection — one per rename, because renames are
/// rare and a connection held across frames would outlive its point.
/// A platform without a backend keeps the title it was created with.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the body's single unsafe act.
fn set_window_title(window: &WindowContext, title: &str) -> bool {
    let Some(hwnd) = pump_target(window) else {
        return false;
    };
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `hwnd` names the live window this `draw` is painting on, and
    // `wide` is a NUL-terminated UTF-16 buffer that outlives the call;
    // `SetWindowTextW` copies the string before it answers.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
            windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void),
            windows::core::PCWSTR(wide.as_ptr()),
        )
    }
    .is_ok()
}

#[cfg(target_os = "macos")]
fn set_window_title(window: &WindowContext, title: &str) -> bool {
    macos_metal_view::set_title(window, title).is_ok()
}

/// This window's X11 id, as baseview created it. An XCB handle names the
/// window when baseview owns it and an Xlib one when the plugin runs inside
/// a host; both are the same integer, and helpers that open their own
/// connection need nothing else.
#[cfg(target_os = "linux")]
fn x11_window_id(window: &WindowContext) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    let Ok(handle) = window.window_handle() else {
        return None;
    };
    match handle.as_raw() {
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        RawWindowHandle::Xlib(handle) => Some(handle.window as u32),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn set_window_title(window: &WindowContext, title: &str) -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, PropMode};
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    // `WindowContext` borrows its handle as the X11 window id — the same
    // identity baseview's own backend created. A connection to the default
    // display is the same one that window lives on.
    let Some(window_id) = x11_window_id(window) else {
        return false;
    };
    let Ok((conn, _screen)) = RustConnection::connect(None) else {
        return false;
    };
    // `_NET_WM_NAME` is the UTF-8 name modern window managers show;
    // `WM_NAME` is the ICCCM fallback the older ones still read.
    let Ok(atom) = x11rb::protocol::xproto::intern_atom(&conn, false, b"UTF8_STRING".as_slice())
    else {
        return false;
    };
    let Ok(utf8) = atom.reply() else {
        return false;
    };
    let Ok(atom) = x11rb::protocol::xproto::intern_atom(&conn, false, b"_NET_WM_NAME".as_slice())
    else {
        return false;
    };
    let Ok(net_wm_name) = atom.reply() else {
        return false;
    };
    conn.change_property8(
        PropMode::REPLACE,
        window_id,
        net_wm_name.atom,
        utf8.atom,
        title.as_bytes(),
    )
    .is_ok()
        && conn
            .change_property8(
                PropMode::REPLACE,
                window_id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )
            .is_ok()
        && conn.flush().is_ok()
}

/// The size pump's answer for a guest engine: the border drag is about
/// to give the window a client size — take it, and put a frame of it on
/// the screen before the rectangle exists. `Embedded::resize` adopts the
/// size (chain rebuild included), `Embedded::frame` draws and presents,
/// all synchronously, inside the window's `WM_WINDOWPOSCHANGING`; the
/// compositor then scales a picture that already is the rectangle's own
/// to the rectangle, which is the stretch the drag used to show.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the body's single unsafe act.
unsafe extern "system" fn pump_guest<U: frost::Process + 'static>(
    context: *mut std::ffi::c_void,
    width: u32,
    height: u32,
) {
    let _trace = PumpTrace::new(width, height);
    // SAFETY: `context` is the address of the boxed engine `spawn_engine`
    // registered it for, and `Engine::drop` disarms before the box dies;
    // the call arrives on the window's GUI thread — the thread that
    // built this engine — from inside the window's own message, while no
    // baseview handler call, the engine's only other borrower, is on the
    // stack (the sizing loop runs between dispatches, never within one).
    let engine = unsafe { &mut *(context.cast::<Engine<U>>()) };
    engine.embedded.resize((width, height), engine.scale);
    let drawn = engine.embedded.frame();
    // A failed frame is the engine's own recovery story — surface loss
    // and device loss are answered by the next `tick`; the pump asks
    // again at the next mouse move either way. A frame that *landed*
    // leaves its size for `resized()`: the `WM_SIZE` reporting this
    // rectangle has nothing left to paint.
    let drew = drawn.is_ok();
    engine.pumped = drew.then_some((width, height));
    _trace.done(drew);
}

/// One line per pumped frame when the `trace` feature compiled tracing in
/// and `NICE_TRACE` names a file: proof of exactly which pumped steps drew
/// and which did not, with the sizes and wall clock to line up against the
/// probe's samples. With the feature off the type is a fieldless stand-in
/// and the pump's two instrumented lines compile away — the pump runs
/// inside a sizing loop, where an unasked-for clock, format or file write
/// is a stall nobody wanted.
#[cfg(all(windows, feature = "trace"))]
struct PumpTrace {
    begun: std::time::Instant,
    width: u32,
    height: u32,
}

#[cfg(all(windows, feature = "trace"))]
impl PumpTrace {
    fn new(width: u32, height: u32) -> Self {
        Self {
            begun: std::time::Instant::now(),
            width,
            height,
        }
    }

    fn done(self, drew: bool) {
        pump_trace(&format!(
            "{:>9.3} s  pump_guest {:>4}x{:<4} {} {:>6.2} ms",
            process_seconds(),
            self.width,
            self.height,
            if drew { "drew" } else { "skipped" },
            self.begun.elapsed().as_secs_f64() * 1000.0,
        ));
    }
}

#[cfg(all(windows, not(feature = "trace")))]
struct PumpTrace;

#[cfg(all(windows, not(feature = "trace")))]
impl PumpTrace {
    fn new(_width: u32, _height: u32) -> Self {
        Self
    }

    fn done(self, _drew: bool) {}
}

/// One line to the `NICE_TRACE` file when the `trace` feature is compiled
/// in and the variable names one; silent otherwise. The cold call sites —
/// once per engine, never per pumped step — may format unconditionally:
/// a line is cheap there, and the sink is what costs. The per-frame line
/// is [`PumpTrace`], whose off form neither formats nor reads anything.
#[cfg(windows)]
pub(crate) fn pump_trace(line: &str) {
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

/// Seconds since some fixed point in this process's life, for stamping
/// trace lines so a rack's lines and a plugin's lines sort together.
#[cfg(all(windows, feature = "trace"))]
fn process_seconds() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// Paint to the display's tempo instead of a host's: once per retrace of
/// the monitor this window is on, post a redraw through baseview's own
/// wake API — the same call `EditorHandle` uses from elsewhere in the
/// process — so the window's message loop stays the only painter.
///
/// The clock replaces two fragile rhythms. The first is a host forcing
/// `WM_PAINT`: while this clock runs the window carries the claim mark
/// (`nice_common::frame::claim_pacing`), and the rack's paint helper stands down from
/// claimed windows. The second is `draw`'s own re-arm: requesting the next
/// frame the instant this one rendered queues it before the frame can even
/// be seen; the clock asks once per retrace instead.
///
/// Where no retrace can be waited for — a remote session, the basic display
/// driver — the clock degrades to one post per fixed fifteen-millisecond
/// beat. Posts are cheap and the window coalesces outstanding redraws into
/// its next paint, so even the fallback cannot charge a slow frame twice.
///
/// Stopping is a flag, never a join: the drop runs on the window's GUI
/// thread, which may be exactly where a paint is pending. A post that races
/// the window's destruction lands on a dead HWND and fails in `PostMessage`
/// harmlessly.
///
/// Started only for a window this process owns (`standalone`, no parent): a
/// hosted panel that marked the window it was invited into would silence its
/// host's paint helper and then post into a queue the host, not the plugin,
/// pumps — which is a panel that never repaints except when the host happens
/// to invalidate it.
#[cfg(windows)]
struct FrameClock {
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(windows)]
impl FrameClock {
    fn start(window: &WindowContext) -> Option<Self> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let hwnd = pump_target(window)?;
        let waker = window.waker();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        std::thread::Builder::new()
            .name("nice-editor-retrace".to_owned())
            .spawn(move || {
                let mut clock = retrace::Clock::new();
                loop {
                    let ticked = match clock.as_mut().map(|clock| clock.wait(hwnd)) {
                        Some(retrace::Beat::Ticked) => true,
                        // A display that will not answer: stop waiting, and
                        // let the fallback beat below carry the tempo.
                        Some(retrace::Beat::Dead) => {
                            clock = None;
                            false
                        }
                        Some(retrace::Beat::Missed) | None => false,
                    };
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    waker.request_redraw();
                    if !ticked {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                }
            })
            .ok()?;
        // The mark is best effort: without it the host paints a few frames
        // twice, which is the old behaviour, not a fault.
        nice_common::frame::claim_pacing(hwnd);
        Some(Self { stopped })
    }
}

#[cfg(windows)]
impl Drop for FrameClock {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.stopped.store(true, Ordering::Release);
    }
}

/// Linux only: the panel's own beat, posted as a poll because that is the
/// one door into this window that opens without the platform's leave.
///
/// baseview gates its X11 draws on the server's Present completion: `draw`
/// runs once a `PresentCompleteNotify` answers for the window, and the next
/// is asked for only after that answer lands. Under XWayland the answer is
/// a compositor commit, a commit is caused by damage, and damage is caused
/// by drawing — so the first request (for any presentation at all) is
/// granted, the one after it waits for a commit only frames could cause,
/// and the gate closes on itself. The panel then paints when the pointer
/// happens to drag a completion along, which is the tuner needle sitting
/// still between gestures. A native X server turns this clock honestly,
/// and the beat stands down unseen (see [`PluginWindow::poll`]).
///
/// A redraw request cannot carry this beat — that is the gated path — but
/// a poll request wakes the loop, and baseview answers polls on the
/// window's own thread, which is where drawing belongs and is the same
/// thread `draw` would run on. Posts coalesce into one answer per loop
/// pass, so the beat cannot charge a slow frame twice.
///
/// Stopping is a flag, never a join, as with [`FrameClock`]: the drop runs
/// on the window's GUI thread, and a post that races the window's
/// destruction wakes a loop that is already on its way out.
#[cfg(all(unix, not(target_os = "macos")))]
struct PollClock {
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(all(unix, not(target_os = "macos")))]
impl PollClock {
    fn start(window: &WindowContext) -> Option<Self> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let waker = window.waker();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        std::thread::Builder::new()
            .name("nice-editor-poll".to_owned())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    waker.request_poll();
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            })
            .ok()?;
        Some(Self { stopped })
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
impl Drop for PollClock {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.stopped.store(true, Ordering::Release);
    }
}

impl<U: frost::Process + 'static> PluginWindow<U> {
    pub fn new(
        window: WindowContext,
        state: Arc<dyn WindowState>,
        factory: Factory<U>,
        config: WindowConfig,
        gui_context: Option<GuiContext>,
        standalone: bool,
    ) -> Result<Self, HandlerError> {
        let chords = Arc::new(Chords::new());
        // The window tells its owner what window it is, before the factory has
        // built anything: a hosted panel can lend this handle to a guest editor
        // (a rack hanging a card's window inside its own panel), and the offer
        // must stand before the first click can ask. Weak in baseview's sense —
        // after the host takes the window back it answers `Unavailable`, and
        // that answer is the taker's cue to let go.
        state.adopted(window.platform_handle());
        // …and the thread its beats will arrive on, with the door into it.
        // On Windows and macOS this names the caller's own thread — the host
        // main thread — and a body standing there changes nothing. On X11 it
        // names baseview's window thread, and a body that stands on one
        // thread (see `PanelThread`) moves to this one until the panel lets
        // go. This call runs on that very thread: baseview builds handlers
        // where they will work.
        state.adopted_thread(&PanelThread::new(
            std::thread::current().id(),
            window.waker(),
        ));
        let frame = FrameDriver {
            window: window.clone(),
            engine: RefCell::new(None),
            factory,
            config,
            gui_context,
            chords: Arc::clone(&chords),
            frames: std::sync::atomic::AtomicU64::new(0),
            standalone,
            #[cfg(windows)]
            last_cpu_ms: std::cell::Cell::new(0.0),
        };
        // The retrace clock rides the window's whole life, from before the
        // first frame to the drop that closes the editor - in a window this
        // process owns. A hosted editor is not such a window: its paint belongs
        // to whoever invited the panel in, and marking that window as
        // self-pacing tells a host's paint helper to stand down while the posts
        // that were supposed to replace it land in a queue the plugin does not
        // pump. A hosted panel therefore keeps the host's clock: the 15 ms
        // chain it arms itself, or — in a host of the family that stamps the
        // child [`nice_common::frame::host_paces`] — the host's own poke per
        // displayed frame, which `draw` recognizes and asks no timer to
        // duplicate.
        #[cfg(windows)]
        let frame_clock = if standalone {
            FrameClock::start(&window)
        } else {
            None
        };
        #[cfg(windows)]
        let retrace_paced = frame_clock.is_some();
        // X11 keeps no host clock for a hosted panel and no honest
        // platform one under XWayland, so the panel beats for itself —
        // standalone included, whose window is the same gated loop.
        #[cfg(all(unix, not(target_os = "macos")))]
        let poll_clock = PollClock::start(&window);
        let this = Self {
            window,
            frame,
            state,
            standalone,
            chord: Cell::new(Chord::default()),
            chords,
            geom_saved: Cell::new(None),
            geom_pending: Cell::new(None),
            persisted_at: Cell::new(None),
            #[cfg(windows)]
            frame_clock,
            #[cfg(windows)]
            retrace_paced,
            #[cfg(windows)]
            host_paced: Cell::new(false),
            #[cfg(all(unix, not(target_os = "macos")))]
            poll_clock,
            #[cfg(all(unix, not(target_os = "macos")))]
            paints: Cell::new(0),
            #[cfg(all(unix, not(target_os = "macos")))]
            poll_mark: Cell::new(0),
            #[cfg(target_os = "linux")]
            aspect_written: Cell::new(None),
            title_applied: std::cell::RefCell::new(None),
            title_offered: std::cell::RefCell::new(None),
            #[cfg(windows)]
            keys_claimed: Cell::new(false),
        };
        this.frame.spawn_engine()?;
        #[cfg(all(windows, feature = "unsafe"))]
        if this.standalone && this.state.allow_placement() {
            let _ = window_position::restore(
                &this.window.platform_handle(),
                this.state.pending_position(),
            );
        }
        // Arm the drag lock before the first border drag: the sizing loop
        // asks WM_SIZING before it has ever sent a WM_SIZE, so waiting for
        // resized() would leave the first drag's first step unclamped.
        #[cfg(all(windows, feature = "unsafe"))]
        this.update_drag_lock();
        #[cfg(target_os = "macos")]
        this.update_macos_drag_lock();
        #[cfg(target_os = "linux")]
        this.update_x11_drag_lock();
        this.state.resized(this.window.size());
        this.persist_geometry();
        #[cfg(target_os = "macos")]
        if this.standalone {
            macos_metal_view::activate_standalone();
        }
        Ok(this)
    }

    #[cfg(target_os = "macos")]
    fn update_macos_drag_lock(&self) {
        if !self.standalone {
            return;
        }
        let hint = self
            .state
            .resize_hint()
            .unwrap_or(self.frame.config.resize_hint);
        let minimum = self
            .state
            .minimum_size()
            .unwrap_or(self.frame.config.min_size);
        let lock = crate::sizing::locked_aspect(hint)
            .map(|(ratio, _)| (ratio, [f64::from(minimum.width), f64::from(minimum.height)]));
        let _ = macos_metal_view::set_drag_aspect(&self.window.platform_handle(), lock);
    }

    /// Keep this window's native size hints on the editor's aspect ratio.
    /// X11 asks the window manager to hold a window inside
    /// `WM_NORMAL_HINTS` while the border is dragged, so a hint whose
    /// minimum aspect equals its maximum locks the drag itself — the
    /// native-drag-lock each other platform uses its own way: Windows
    /// edits the rect at `WM_SIZING` (`window_position::lock_ratio`),
    /// macOS answers through `contentAspectRatio`
    /// ([`macos_metal_view::set_drag_aspect`]). With the hint in force the
    /// drag never leaves the ratio, and the after-the-fact correction in
    /// `resized()` stays what it is on every platform: an answer to
    /// programmatic sizes, not to the operator. The hint is merged into
    /// whatever baseview wrote at creation — its minimum size included —
    /// and travels to the server only when the wanted ratio differs from
    /// the one last written; a write that fails is spent, because a window
    /// this process cannot reach will not start answering by being asked
    /// every frame.
    #[cfg(target_os = "linux")]
    fn update_x11_drag_lock(&self) {
        use x11rb::connection::Connection;
        use x11rb::properties::{AspectRatio, WmSizeHints};
        use x11rb::rust_connection::RustConnection;
        if !self.standalone {
            return;
        }
        let hint = self
            .state
            .resize_hint()
            .unwrap_or(self.frame.config.resize_hint);
        let wanted = crate::sizing::locked_aspect(hint)
            .map(|(_, (width, height))| (width as i32, height as i32));
        if self.aspect_written.get() == wanted {
            return;
        }
        self.aspect_written.set(wanted);
        let Some(window_id) = x11_window_id(&self.window) else {
            return;
        };
        let Ok((conn, _screen)) = RustConnection::connect(None) else {
            return;
        };
        // Read what is there so baseview's minimum survives the edit; a
        // window that answers no hints simply starts from an empty one.
        let Ok(cookie) = WmSizeHints::get_normal_hints(&conn, window_id) else {
            return;
        };
        let Ok(current) = cookie.reply() else {
            return;
        };
        let mut hints = current.unwrap_or_default();
        hints.aspect =
            wanted.map(|(num, den)| (AspectRatio::new(num, den), AspectRatio::new(num, den)));
        if hints.set_normal_hints(&conn, window_id).is_err() {
            return;
        }
        let _ = conn.flush();
    }

    /// Keep the Windows border-drag loop locked to the current hint. A
    /// failed lock is not worth an error: resized()'s correction still
    /// keeps the window on its ratio, just less smoothly.
    #[cfg(all(windows, feature = "unsafe"))]
    fn update_drag_lock(&self) {
        if !self.standalone {
            return;
        }
        let hint = self
            .state
            .resize_hint()
            .unwrap_or(self.frame.config.resize_hint);
        let minimum = self
            .state
            .minimum_size()
            .unwrap_or(self.frame.config.min_size);
        let locked = match crate::sizing::locked_aspect(hint) {
            Some((ratio, _)) => window_position::lock_ratio(
                &self.window.platform_handle(),
                ratio,
                [minimum.width as f64, minimum.height as f64],
            ),
            None => window_position::unlock(&self.window.platform_handle()),
        };
        let _ = locked;
    }

    /// Poll placement where the platform wrapper exposes it. Size persistence
    /// runs directly in the resize path on all platforms.
    #[cfg(all(windows, feature = "unsafe"))]
    fn track_geometry(&self) {
        if !self.standalone {
            return;
        }
        if !self.state.allow_placement() {
            return;
        }
        if let Ok(position) = window_position::top_left(&self.window.platform_handle()) {
            self.state.set_position(position);
            self.persist_geometry();
        }
    }

    fn persist_geometry(&self) {
        if !self.standalone {
            return;
        }
        let size = self.state.logical_size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return; // Minimization must not replace the last usable size.
        }
        let position = self.state.position();
        let geometry = WindowGeom {
            x: position.map(|point| point.0),
            y: position.map(|point| point.1),
            width: size.width,
            height: size.height,
        };
        if self.geom_saved.get() == Some(geometry) {
            return;
        }
        if self.geom_pending.get() != Some(geometry) {
            self.geom_pending.set(Some(geometry));
            if self
                .persisted_at
                .get()
                .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(250))
            {
                return; // Mid-resize flood: write when the size comes to rest.
            }
        }
        match self.state.save_geometry(geometry) {
            Ok(()) => self.geom_saved.set(Some(geometry)),
            Err(error) => eprintln!(
                "{}: could not save window geometry: {error}",
                self.frame.config.title
            ),
        }
        self.persisted_at.set(Some(std::time::Instant::now()));
    }

    /// Stamp the caption where the player can read it, whichever window owns
    /// the caption: `Nice Echo - Drum Classic 1`, settling back to the bare
    /// module title when the panel has nothing to add.
    ///
    /// **A window this process owns outright** is renamed here. Every desktop
    /// platform has its own door for it (see [`set_window_title`]); the applied
    /// stamp records only names that landed, so a rename that fails — a mac
    /// window not yet attached, say — simply asks again next frame.
    ///
    /// **A panel hosted in someone else's window** cannot reach that window's
    /// caption: neither CLAP nor VST3 gives a plugin a way to ask, and its own
    /// window — or, on macOS, its own view — has no caption to wear. So it
    /// offers the same words to the host through
    /// [`nice_common::frame::offer_title`] — the child's own window text on
    /// Windows, its own associated object on macOS, in neither case ever
    /// drawn, with a mark saying they are a caption — and
    /// asks back whether they were [`nice_common::frame::title_taken`], which is what tells
    /// the panel to leave its own line of news out of the drawing. A host that
    /// does not know the arrangement leaves that answer false, and the panel
    /// says it out loud itself, as it did before any of this.
    fn sync_title(&self) {
        let suffix = self.state.title_suffix();
        if self.standalone {
            if *self.title_applied.borrow() == suffix {
                return;
            }
            let text = match &suffix {
                Some(suffix) => format!("{} - {}", self.frame.config.title, suffix),
                None => self.frame.config.title.to_owned(),
            };
            let landed = set_window_title(&self.window, &text);
            if trace_on() {
                use std::sync::atomic::{AtomicBool, Ordering};
                static STAMPED: AtomicBool = AtomicBool::new(false);
                if !STAMPED.swap(true, Ordering::Relaxed) {
                    #[cfg(target_os = "macos")]
                    let thread = macos_metal_view::is_main_thread();
                    #[cfg(not(target_os = "macos"))]
                    let thread = true;
                    eprintln!(
                        "[editor] '{}': standalone rename to {text:?}, landed {landed}, main thread {thread}",
                        self.frame.config.title
                    );
                }
            }
            if landed {
                *self.title_applied.borrow_mut() = suffix;
            }
            return;
        }
        // Hosted. An offer is a write to a window (or, on macOS, to a view),
        // so it is made only when the words changed; the answer is a property
        // read, cheap enough to ask every
        // frame, and it is asked even of a panel with nothing to offer: nothing
        // offered means nothing taken, and the panel keeps its line.
        if let Some(target) = caption_target(&self.window) {
            let want = suffix.map(|suffix| format!("{} - {}", self.frame.config.title, suffix));
            if want != *self.title_offered.borrow() {
                if trace_on() && want.is_some() {
                    let planted = nice_common::frame::ancestry_debug(target);
                    eprintln!(
                        "[editor] '{}': hosted offer {want:?} to target {target:#x}{}",
                        self.frame.config.title,
                        if planted.is_empty() {
                            String::new()
                        } else {
                            format!(", planted {planted}")
                        }
                    );
                }
                match &want {
                    Some(want) => {
                        if nice_common::frame::offer_title(target, want) {
                            *self.title_offered.borrow_mut() = want.clone().into();
                        } else if trace_on() {
                            eprintln!(
                                "[editor] '{}': hosted offer declined (no view, or not the main thread)",
                                self.frame.config.title
                            );
                        }
                    }
                    None => *self.title_offered.borrow_mut() = None,
                }
            }
            self.state
                .host_took_title(want.is_some() && nice_common::frame::title_taken(target));
        }
    }

    /// Say, to whoever built the window above this one, that the keyboard
    /// belongs here: mark this window [`nice_common::frame::claim_keys`], once.
    ///
    /// The mark is the whole arrangement. A host of the family hands it the
    /// focus while its own frame holds that focus, Windows then sends
    /// `WM_KEYDOWN` and `WM_CHAR` to this window's own procedure, and
    /// [`PluginWindow::on_event`] turns them into panel input the same way it
    /// has always turned the mouse into panel input. A host that does not know
    /// the arrangement never reads the mark and the panel's keys stay as mute
    /// as they have always been in a foreign host — the arrangement needs no
    /// answer back, so this claims once and asks nothing ever again.
    ///
    /// Made from `draw` rather than from `new` because while the host has not
    /// yet given this window a parent there is no window here at all to mark;
    /// a failed claim is the window not existing yet, and the next frame asks
    /// once more until it lands.
    #[cfg(windows)]
    fn sync_keys(&self) {
        if self.standalone || self.keys_claimed.get() {
            return;
        }
        if let Some(hwnd) = pump_target(&self.window)
            && nice_common::frame::claim_keys(hwnd)
        {
            self.keys_claimed.set(true);
        }
    }
}

#[cfg(all(windows, feature = "unsafe"))]
impl<U: frost::Process + 'static> Drop for PluginWindow<U> {
    fn drop(&mut self) {
        if self.standalone {
            // The subclass dies with the window, but dropping the lock-table
            // entry keeps a later window that reuses the HWND number from
            // inheriting a stale aspect ratio.
            let _ = window_position::unlock(&self.window.platform_handle());
        }
    }
}

impl<U: frost::Process + 'static> WindowHandler for PluginWindow<U> {
    fn draw(&self) -> Result<(), HandlerError> {
        // Whatever a body handed over from another thread runs before this
        // beat — here or on the poll below, whichever comes first, because
        // the waiters cannot know which will, and neither path may starve.
        self.state.drain_calls();
        #[cfg(target_os = "macos")]
        if macos_metal_view::in_live_resize(&self.window.platform_handle())
            && let Ok(mut guard) = self.frame.engine.try_borrow_mut()
            && let Some(engine) = guard.as_mut()
        {
            engine.embedded.invalidate_cursor_position();
        }
        #[cfg(all(windows, feature = "unsafe"))]
        self.track_geometry();
        self.sync_title();
        #[cfg(windows)]
        self.sync_keys();
        // The beat's cost, measured where it is actually paid: this thread,
        // this frame, and named by the engine's own clock — what it drew,
        // from after the surface acquire to the command submission. No
        // outside clock can name it: a host's stop watch around a poke also
        // swallows the wake-up of this thread and either of the swap
        // chain's waits, and those waits are the driver admitting a frame
        // at the host's beat, not this panel drawing.
        self.frame.tick()?;
        #[cfg(target_os = "macos")]
        self.update_macos_drag_lock();
        #[cfg(target_os = "linux")]
        self.update_x11_drag_lock();
        #[cfg(all(unix, not(target_os = "macos")))]
        self.paints.set(self.paints.get() + 1);
        if let Some(size) = self.state.take_resize_request() {
            #[cfg(target_os = "macos")]
            let maximized = macos_metal_view::window_layout(&self.window.platform_handle())
                .ok()
                .flatten()
                .is_some_and(|layout| layout.maximized);
            #[cfg(not(target_os = "macos"))]
            let maximized = false;
            if !maximized && let Err(error) = self.window.resize(size) {
                // A host may refuse a resize; keep the current editor usable.
                eprintln!(
                    "{}: editor resize declined: {error}",
                    self.frame.config.title
                );
            }
        }
        // Use Baseview's coalesced redraw API on every target. On macOS its
        // own display link drives this draw callback; no second link is
        // needed. On Windows the frame clock re-arms when there is one (see
        // [`FrameClock`]): requesting the next frame here would queue it
        // before this one can be seen, ahead of the clock's one beat per
        // retrace. A hosted Windows panel has a third answer: a host of the
        // family stamps the child [`nice_common::frame::host_paces`] and
        // delivers the next frame itself, poke by poke, so the panel asks
        // for none — leaving the ask in would arm baseview's 15 ms timer
        // beside the host's beat, which is the two-clocks fight the mark
        // exists to end.
        #[cfg(not(windows))]
        self.window.request_redraw();
        #[cfg(windows)]
        if !self.retrace_paced {
            // The mark is a fact about a window, never a promise: the
            // child stamped at attach can be recreated under the
            // belief, and a panel that keeps standing down for the
            // vanished handle paints for nobody — its frame stays the
            // colour of its background. So the belief is recomputed
            // every frame from the child that exists now: marked, the
            // beat owns the next ask; unmarked, the panel's own clock
            // takes the next frame back.
            let child = pump_target(&self.window);
            let marked = child.is_some_and(nice_common::frame::host_paced);
            self.host_paced.set(marked);
            if marked {
                // The beat answers back: the frame just painted wore its
                // cost on the child, where the poking host will read it the
                // moment its poke returns — synchronous, so the number is
                // this frame's, never a stale one. A host pokes only what it
                // stamped, so the latch is the whole filter.
                if let Some(child) = child {
                    let microseconds = (self.frame.last_cpu_ms.get() * 1000.0).max(0.0) as u64;
                    nice_common::frame::report_paint(child, microseconds);
                }
            } else {
                self.window.request_redraw();
            }
        }
        Ok(())
    }

    /// The beat's answer, on the window's own thread: a frame, but only
    /// while the platform's present clock stays silent. A native X server
    /// delivers the completions baseview gates `draw` on; this then sees a
    /// paint since the last beat and stands down, leaving the honest clock
    /// the only painter. A failed frame is the engine's own recovery story
    /// — surface loss is answered by the next `tick` — so it goes
    /// unreported here, as it does in `pump_guest`.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn poll(&self) {
        // The 15 ms beat: the door a call posted from another thread comes
        // in on when the present gate is holding `draw` off — which under
        // XWayland is most beats. See `PanelThread`.
        self.state.drain_calls();
        let paints = self.paints.get();
        let fresh = paints != self.poll_mark.replace(paints);
        if fresh {
            return;
        }
        if self.draw().is_ok() {
            // Our own frame, not the platform's: it must not buy the next
            // beat a stand-down.
            self.poll_mark.set(paints + 1);
        }
    }

    fn on_event(&self, event: baseview::Event) -> EventStatus {
        // A native border drag owns the pointer even if Baseview delivers a
        // move to the child view. Wait for a move after AppKit releases it.
        #[cfg(target_os = "macos")]
        if matches!(
            event,
            baseview::Event::Mouse(baseview::MouseEvent::CursorMoved { .. })
        ) && macos_metal_view::in_live_resize(&self.window.platform_handle())
        {
            return EventStatus::Captured;
        }
        // The undo chord first, and off the event rather than off what the panel
        // samples next frame: frost keeps the *level* of a key, and a quick tap
        // can have both its press and its release fall between two frames. The
        // event then goes on to the panel untouched — `Z` still types.
        if let Some(direction) = crate::chord::read(&self.chord, &event) {
            self.chords.note(direction);
        }
        // The panel's verdict comes back with its translation: a file drag it
        // can use has to be accepted here, at the top of this function, or OLE
        // never calls the drop it is asking for. `Captured` is what every other
        // event gets, and what a panel that is not up yet gets — no panel to
        // want the file, no drop.
        let mut status = EventStatus::Captured;
        if let Ok(mut guard) = self.frame.engine.try_borrow_mut()
            && let Some(engine) = guard.as_mut()
        {
            status =
                crate::input::forward(&mut engine.embedded, event, self.window.size().scale_factor);
        }
        // The same law as in `draw`: a panel a family host paces asks for
        // no frame of its own. This line was the timer era's self-heal — the
        // witness that kept a dying redraw chain alive while anyone was
        // touching the panel — but under a host's beat it is that era's
        // disease back through the side door: every mouse move over the
        // panel re-arms baseview's 15 ms timer, and the panel then paints on
        // that chain beside the rack's poke, a whole frame of analysis and
        // encoding per event the host never asked for. The poke is the
        // revival now: an event's picture rides the next beat, one retrace
        // at most away, which is where every other frame's picture rides.
        #[cfg(windows)]
        let paced = self.host_paced.get();
        #[cfg(not(windows))]
        let paced = false;
        if !paced {
            self.window.request_redraw();
        }
        status
    }

    fn resized(&self, new_size: baseview::WindowSize) -> Result<(), HandlerError> {
        #[cfg(target_os = "macos")]
        if let Some(layout) = macos_metal_view::window_layout(&self.window.platform_handle())
            .ok()
            .flatten()
        {
            self.state.maximized_changed(layout.maximized);
        }
        // AppKit owns the outer rectangle on macOS, including during fullscreen
        // transitions. Its resize notification may be inside a frame change.
        // Adopt the reported size without re-entering setContentSize.
        #[cfg(not(target_os = "macos"))]
        {
            let hint = self
                .state
                .resize_hint()
                .unwrap_or(self.frame.config.resize_hint);
            let minimum = self
                .state
                .minimum_size()
                .unwrap_or(self.frame.config.min_size);
            // Windows locks border drags at WM_SIZING so this correction
            // normally only needs to handle programmatic resizes.
            #[cfg(all(windows, feature = "unsafe"))]
            self.update_drag_lock();
            if self.standalone && hint.preserve_aspect_ratio {
                let previous = self.state.logical_size();
                if let Some([width, height]) = crate::sizing::aspect_size(
                    [new_size.logical.width, new_size.logical.height],
                    [f64::from(previous.width), f64::from(previous.height)],
                    [f64::from(minimum.width), f64::from(minimum.height)],
                    hint.aspect_ratio_width as f64 / hint.aspect_ratio_height as f64,
                    None,
                ) {
                    self.window
                        .resize(nice_plug::editor::dpi::LogicalSize::new(width, height))?;
                    return Ok(());
                }
            }
        }
        self.state.resized(new_size);
        self.persist_geometry();
        #[cfg(target_os = "macos")]
        macos_metal_view::prepare(&self.window.platform_handle(), new_size.scale_factor)
            .map_err(|error| HandlerError::from(std::io::Error::other(error)))?;

        // The size pump may have drawn this message's frame inside the
        // message that proposed its rectangle; if it did, the synchronous
        // paint below would draw the same pixels a second time — a full
        // frame's cost, once per drag step.
        #[cfg(windows)]
        let mut painted_by_pump = false;
        {
            let Ok(mut guard) = self.frame.engine.try_borrow_mut() else {
                return Ok(());
            };
            if let Some(engine) = guard.as_mut() {
                // The embedded engine takes a size at once off macOS —
                // layout and chain both (see `Embedded::resize`) — and
                // the synchronous paint below lands content on it before
                // the next composite. During a border drag the size pump
                // has usually drawn this exact rectangle already, inside
                // the message that proposed it; this call answers the
                // resizes the pump does not see — a host panel moved by
                // its DAW, a programmatic size — and reduces to a
                // no-op comparison when the pump got there first.
                engine.scale = new_size.scale_factor;
                engine.embedded.resize(
                    (new_size.physical.width, new_size.physical.height),
                    new_size.scale_factor,
                );
                // The record belongs to the pumped size, and this is the
                // message that reports it: consumed here, matched or not.
                #[cfg(windows)]
                {
                    let now = (new_size.physical.width, new_size.physical.height);
                    painted_by_pump = engine.pumped == Some(now);
                    engine.pumped = None;
                }
            }
        }
        #[cfg(windows)]
        if painted_by_pump {
            return Ok(());
        }
        // Windows's modal sizing loop keeps mouse messages queued for the
        // whole drag, starving WM_PAINT and baseview's redraw timer alike:
        // the border would trail nothing while the content caught up only
        // at pointer pauses. Paint the just-resized surface synchronously.
        // The engine borrow above is released: this re-enters draw().
        #[cfg(all(windows, feature = "unsafe"))]
        if self.standalone {
            let _ = window_position::redraw_now(&self.window.platform_handle());
        }
        Ok(())
    }
}

// Owned by the window thread. Baseview cancels its display/timer callbacks
// when the editor closes.
struct FrameDriver<U: frost::Process + 'static> {
    window: WindowContext,
    /// Boxed so the size pump can hold the engine's address across the
    /// handler's own relocations (see `spawn_engine`).
    engine: RefCell<Option<Box<Engine<U>>>>,
    factory: Factory<U>,
    config: WindowConfig,
    gui_context: Option<nice_plug::context::gui::GuiContext>,
    /// Handed to the panel when the engine is built, and handed over again if the
    /// device is lost and the panel is rebuilt: the box belongs to the window, so
    /// a panel that comes back starts listening on the same one.
    chords: Arc<Chords>,
    /// Ticks answered, for `trace_frame`.
    frames: std::sync::atomic::AtomicU64,
    /// Whether this window is frost's own editor rather than a panel
    /// hosted in someone else's window: a hosted panel's chain goes to a
    /// present desk, so the driver has to know which shape it is
    /// spawning (see [`frost::embedded::EmbeddedConfig::present_desk`]).
    standalone: bool,
    /// Windows only: the CPU milliseconds the last tick that actually drew
    /// cost — zero for one that skipped — taken from the engine's own clock
    /// between surface acquire and command submission. A host-paced frame
    /// wears this on the child window as its paint cost (see
    /// [`nice_common::frame::report_paint`]): `tick` writes it, `draw`
    /// reads it.
    #[cfg(windows)]
    last_cpu_ms: std::cell::Cell<f64>,
}

/// Whether the editor heartbeat lines are wanted. Read once: the variable is set
/// before a plugin is loaded or an editor opened, so there is no moment in which
/// a running editor could change it, and a per-frame `getenv` is not free.
pub(crate) fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NICE_EDITOR_TRACE").is_some())
}

/// One heartbeat every hundred frames, from inside the plugin.
///
/// The host's frame pump asks for one frame at a time and withholds the next
/// request until it can see that the last one was answered, so every fix to a
/// stuck editor ends up asking the same question: are ticks still arriving, and
/// how often? Nothing the host logs can answer that — the frame happens in the
/// plugin, on the host's thread, and the host only knows it posted a message.
/// A hundred frames is about a second and a half at the rate the pump aims for,
/// so a live editor is one line every so often and a silent one is the absence.
fn trace_frame(title: &str, frames: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !trace_on() {
        return;
    }
    let nth = frames.fetch_add(1, Relaxed);
    if nth.is_multiple_of(100) {
        eprintln!("[editor] '{title}': frame {nth}");
    }
}

/// Which graphics API this editor ended up drawing on, and on which adapter.
///
/// A plugin picks its device per window, for a surface the host never sees,
/// while the host has already picked one for its own window. When the two
/// picks disagree the process holds two or three live device contexts and the
/// host's UI thread switches between them once per frame per window — which is
/// the difference between a frame costing a millisecond and a quarter of a
/// second, and it is invisible in every log we kept until this one.
/// `NICE_EDITOR_TRACE=1` prints the pick once per editor, so "moving the rack
/// is laggy with two editors open" is answerable from a log line instead of
/// from a debugger nobody has installed.
fn trace_backend(title: &str, adapter: &wgpu::Adapter) {
    if !trace_on() {
        return;
    }
    let info = adapter.get_info();
    eprintln!(
        "[editor] '{title}': drawing on {:?}, adapter {:?} ({:?})",
        info.backend, info.name, info.device_type
    );
}

impl<U: frost::Process + 'static> FrameDriver<U> {
    fn spawn_engine(&self) -> Result<(), HandlerError> {
        let size = self.window.size();
        let scale = size.scale_factor;

        #[cfg(target_os = "macos")]
        macos_metal_view::prepare(&self.window.platform_handle(), scale)
            .map_err(|error| HandlerError::from(std::io::Error::other(error)))?;
        frost::pin_gpu_backend();
        let instance = frost::gpu_instance();
        let surface = pollster::block_on(async {
            let surface = instance.create_surface(self.window.platform_handle())?;
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    // Match the host's adapter preference. Backend selection is
                    // explicit in gpu_instance; no process environment is changed.
                    compatible_surface: Some(&surface),
                    ..Default::default()
                })
                .await
                .map_err(|e| HandlerError::from_boxed(format!("{e}").into()))?;
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some(self.config.title),
                    required_features: wgpu::Features::empty(),
                    required_limits: frost::embedded::device_limits(&adapter),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    ..Default::default()
                })
                .await
                .map_err(|e| HandlerError::from_boxed(e.to_string().into()))?;
            Ok::<_, HandlerError>((surface, adapter, device, queue))
        })?;
        let (surface, adapter, device, queue) = surface;
        trace_backend(self.config.title, &adapter);

        let mut surface_config = surface
            .get_default_config(
                &adapter,
                size.physical.width.max(1),
                size.physical.height.max(1),
            )
            .ok_or_else(|| HandlerError::from_boxed("no surface config".into()))?;
        // Plugins must never block the host main thread:
        surface_config.present_mode = wgpu::PresentMode::AutoNoVsync;
        surface.configure(&device, &surface_config);
        let format = surface_config.format;

        let (scene, ui) = (self.factory)(self.gui_context.clone(), Arc::clone(&self.chords));

        // The instance and the adapter move in: frost keeps both for capability
        // queries, and both must be the very ones this device and surface came
        // from — wgpu 30 scopes every id to its instance's registry.
        let embedded = Embedded::new(
            &instance,
            device.clone(),
            queue.clone(),
            adapter,
            surface,
            format,
            (size.physical.width, size.physical.height),
            scale,
            scene,
            ui,
            // A hosted panel never pays a display wait on the host's
            // thread: the present desk takes the chain and every wait
            // the compositor makes for it. frost's own standalone editor
            // keeps the inline chain, where that wait is its own clock.
            // The desk's first proving ground is Windows' compositor,
            // which waits inside `present` whatever the present mode
            // promises; the other platforms keep the arrangement that
            // has always worked there.
            EmbeddedConfig {
                present_desk: !self.standalone && cfg!(windows),
                ..EmbeddedConfig::default()
            },
        );

        // The engine lives in a box: the size pump is armed on the box's
        // address, and a box's contents do not move when anything else
        // does — the `RefCell`, the `FrameDriver`, the window handler
        // itself may be relocated freely without disturbing it.
        // (Only Windows mutates it here, to arm that pump; elsewhere the
        // box is filled and moved whole.)
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut engine = Box::new(Engine {
            instance,
            embedded,
            format,
            scale,
            #[cfg(windows)]
            pump_hwnd: pump_target(&self.window),
            #[cfg(windows)]
            pumped: None,
        });
        // A border drag of this window will now draw each size it is
        // about to show before showing it (`frost::embedded`'s size
        // pump); a panel inside a host has no border to drag, but every
        // rectangle the host proposes for it gets the same answer.
        #[cfg(windows)]
        if let Some(hwnd) = engine.pump_hwnd {
            let engine_ptr: *mut Engine<U> = std::ptr::from_mut(&mut *engine);
            let armed = frost::embedded::attach_size_pump(hwnd, pump_guest::<U>, engine_ptr.cast());
            crate::window::pump_trace(&format!("guest pump armed hwnd={hwnd} ok={armed}"));
        }
        *self.engine.borrow_mut() = Some(engine);
        Ok(())
    }

    fn tick(&self) -> Result<(), HandlerError> {
        trace_frame(self.config.title, &self.frames);
        let Ok(mut guard) = self.engine.try_borrow_mut() else {
            // Somebody else holds the engine — a size pump mid-frame. This
            // tick drew nothing, and a frame that did nothing reports
            // nothing rather than repeating the last one's cost.
            #[cfg(windows)]
            self.last_cpu_ms.set(0.0);
            return Ok(());
        };
        match guard.as_mut() {
            Some(engine) => match engine.embedded.frame() {
                // frame() may return Ok while having drawn nothing: the
                // honest loss signal is surface_lost(). Repair in place with
                // a fresh surface — on the SAME instance as device/adapter
                // (see Engine::instance).
                Ok(()) => {
                    if engine.embedded.surface_lost() {
                        let fresh = engine
                            .instance
                            .create_surface(self.window.platform_handle())
                            .map_err(|e| HandlerError::from_boxed(e.to_string().into()))?;
                        engine.embedded.replace_surface(fresh, engine.format);
                    }
                    // The frame's cost, from the engine's own clock: what
                    // it drew, with the swap chain's waits left out —
                    // those are the driver admitting a frame, and the beat
                    // that pays for them belongs to the host's meter, not
                    // to this panel's name.
                    #[cfg(windows)]
                    self.last_cpu_ms.set(engine.embedded.last_frame_cpu_ms());
                    #[cfg(target_os = "macos")]
                    if !self.standalone {
                        let micros = (engine.embedded.last_frame_cpu_ms() * 1000.0).max(0.0) as u64;
                        macos_metal_view::report_editor_work(
                            &self.window.platform_handle(),
                            micros,
                        );
                    }
                    Ok(())
                }
                // SizeInvalid = zero-sized panel mid-collapse: nothing was
                // ever presented, so there is nothing "lost"; `resize`
                // resumes. Never surface it to baseview — a HandlerError
                // tears the window down.
                Err(FrameError::SizeInvalid) => {
                    #[cfg(windows)]
                    self.last_cpu_ms.set(0.0);
                    Ok(())
                }
                // The device is gone: rebuild device+surface+scene wholesale;
                // the baseview window itself is still alive.
                Err(FrameError::DeviceLost) | Err(_) => {
                    #[cfg(windows)]
                    self.last_cpu_ms.set(0.0);
                    drop(guard);
                    *self.engine.borrow_mut() = None;
                    self.spawn_engine()
                }
            },
            None => {
                #[cfg(windows)]
                self.last_cpu_ms.set(0.0);
                self.spawn_engine()
            }
        }
    }
}
