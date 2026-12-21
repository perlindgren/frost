# Linux editor frames, size hints, and the black band

> Written 2026-12-21, after tracing one rack-hosted editor (Nice Eq, 900:560)
> through a real KWin border drag with a 200 ms geometry tracer. Every claim
> below is either read off the live X server (`xprop`, `xwininfo`, the
> geometry trace) or quoted from the compositor's own source; nothing is
> inferred from a code read alone. Where the source was read, the commit is
> named.

## 1. What a Linux frame is

On Wayland (and on X11 sessions), a rack-hosted editor is not a window the
rack process draws: the X11 loop in `editors/x11.rs` owns a plain top-level
Xlib window per editor, hands its handle to the plugin, publishes ICCCM size
hints on it, and folds configure events back into the session. The shape the
plugin insists on is asked once at open — the same once-at-open question the
Windows frames put to the plugin (see
[windows-size-pump.md](windows-size-pump.md)) — and published as
`WM_NORMAL_HINTS` with the minimum size and `min aspect == max aspect`, the
ICCCC peer of `lock_ratio` and `contentAspectRatio`.

Whether that pin is *enforced during a border drag* is entirely the
compositor's decision, and the compositors disagree.

## 2. Who honors the hints

| Compositor | Aspect honored on user drag | Notes |
| --- | --- | --- |
| KWin ≤ 6.7 (incl. SteamOS 3.9.x stable, the whole installed Deck/Machine fleet) | yes | FVWM-derived quantization in `X11Window::constrainClientSize` |
| KWin 6.8+ (Arch, Fedora 45, SteamOS 3.10 preview) | **no** | removed by `b014fa0a` "Drop SizeMode" (2026-07-09): *"geometry constraining code is not properly implemented for things like aspect ratio. If the xdg-shell gets size hints such as aspect ratio, let's reconsider this."* Min/max size still honored; the "Strict Geometry" window rule survives with no callers |
| GNOME / mutter, wlroots-family WMs | yes | they read `WM_NORMAL_HINTS` directly |
| Gamescope (Valve devices, gaming mode) | n/a | no draggable decorated borders exist; `steamcompmgr` honors size hints only for fixed-size windows (`min == max`) |

The removal hurts only under Wayland because of what replaced KWin's
management: an Xwayland window reaches the compositor as an `xdg_toplevel`,
and xdg-toplevel carries `set_min_size`/`set_max_size` and **no aspect-ratio
request at all**. The ratio is dropped at translation; there is no client-side
setting that survives it on KWin 6.8.

## 3. Expected appearance on a non-honoring compositor — not a bug

On KWin 6.8 and anything else that ignores the hints:

* **While dragging**, the compositor owns the window's shape and gives it
  whatever the pointer asks for; the plugin renders at that real size, so a
  ratio-locked UI shows **stretched or letterboxed canvas — a black band —
  for the duration of the drag. This is expected**, and will remain expected
  until the two upstream items in §6 land. The rack deliberately sends no
  corrective resize during the drag: KWin re-imposes its own size after every
  refused correction, and a refused request is exactly the flicker a user
  drags through (measured: a 200 ms trace across a five-second drag shows
  the compositor proposing 1066×668, 1295×785, 1315×488 …).
* **On release**, once the frame has been quiet for 250 ms, the settle chain
  in `x11.rs` re-requests the fitted ratio until the server itself reports
  the frame on it (typically a few ticks; capped at 60 requests and 30 s).
  The window visibly snaps to exact 900:560 about a third of a second after
  letting go. This client-answers-the-configure round trip is the same
  mechanism native Wayland clients (mpv et al.) use, and KWin's own fix for
  its bug 479547 assumes it.

Compositors in the "yes" row never enter this state at all: their drag is
quantized to the ratio up front and the settle chain never fires.

## 4. What the rack does

* Publishes the hints before the frame is ever mapped, so a compositor that
  reads them at manage time sees the full picture (verified with `xprop` on
  the live frame: `min aspect ratio == max aspect ratio`, `program specified
  minimum size`).
* Refits programmatic sizes (a restored wide geometry) before mapping, so a
  session restore opens on-ratio.
* Settles as in §3 afterwards.
* The property has a permanent live test,
  `an_imposed_off_ratio_size_ends_back_on_the_ratio` (ignored unless
  `NICE_RACK_TEST_X11=1` and a plugin path are given): an off-ratio size
  imposed from a second connection must end back on the ratio.

## 5. The nested rack, and the thread a panel beats on

Drop `Nice Rack.clap` into a rack and the panel is at first a solid purple
window — on Mesa, the colour a mapped X window that was never drawn shows.
The cause is not rendering at all: it is threading. The rack's body follows
one thread by an ABI rule (its children are live CLAP instances), and the
platform decides which thread a panel's beats arrive on. Windows delivers
`WM_PAINT` to the window-owning thread and macOS beats views on AppKit's
main thread, and both are the thread that instantiated the plugin — so the
nested rack works there unchanged. X11 is the odd one: baseview gives its
window a thread of its own, so every beat arrives on a stranger to the
body's thread, and the body declines them all (`body::Main`'s one-thread
rule) forever. The engine runs, frames tick, nothing is ever drawn.

The rack therefore does not fight the arrangement; it moves to it. When the
panel adopts its window it names its thread (`nice_plugin::PanelThread`) and
the rack relocates its one thread there for as long as the panel stands. The
calls that keep arriving on the host's main thread afterwards — the upkeep
pump, an activation while the panel is open, the final stop — are *posted*
to the panel's loop and run by its next beat before that beat's frame
(`Main::served`), the same turn-taking the inline calls always had, now
across a thread the backend moved. When the panel closes the thread, and
any call still in the mail, come back to where the rack was born. No host
cooperation is asked for — the wake rides baseview's poll waker, the door
`PollClock` documented as opening without the platform's leave — which is
why this also holds inside a third-party DAW. The property stands guarded
by a permanent live test, `a_nested_rack_panel_paints_its_first_frame`:
an opened, visible nested panel ends up drawn, its pixels no longer the
uniform nothing of an untouched buffer.

## 6. The two upstream fixes that retire this behavior

1. **xdg-shell gains size hints (aspect ratio included).** Named as the
   precondition in `b014fa0a`; open pressure from KDE bug 507491 and every
   ratio-locked client on the desktop.
2. **KWin restores the user-resize constraint** once it can get the ratio at
   all — for X11/Xwayland windows directly from `WM_NORMAL_HINTS`, which its
   6.8 code still reads for min/max size.

When both land, drags pin natively again with **no rack change**: the hints
are already published, the compositor starts enforcing them up front, and the
settle chain goes dormant because its quiet-frame precondition no longer
occurs. Until then, §3 is the documented look.
