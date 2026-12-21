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

## 6. The nested rack, and the file drop that never arrives

The same nesting refuses files. Drag a plugin onto a nested rack's panel
under Xwayland and the pointer shows the no-drop circle — yet the identical
drop works on native X11 and inside every other host. The cause is again
the platform, not the rack: Xwayland's XDND emulation delivers drops only
to *top-level* X windows, so the compositor's drop lands on the editor's
frame, and the baseview child underneath — `XdndAware` though it is — hears
nothing. On native X11 the drag goes straight to the child and the panel's
own receiver works untouched.

By the time the rack can act, the drop is already a winit `DroppedFile`
event on the frame, and the one door left into the panel is the one the
desktop itself uses. The rack replays the drop (`rack_window_input::
deliver_file_drop`): it becomes a one-shot XDND *source* on a connection of
its own — a one-pixel, never-mapped window owning `XdndSelection`, a server
timestamp taken honestly from a property notify — and walks the child
through exactly the messages a file manager would have delivered:
`XdndEnter` offering `text/uri-list`, `XdndPosition` at the real pointer,
`XdndDrop`, the panel's `SelectionRequest` answered with the file as a
`file://` URI, and its `XdndFinished` read back as the verdict. Nothing
asks the plugin to know or agree to anything — this is the protocol, not an
arrangement — so a third-party plugin whose GUI is a baseview child is
served the same as our own rack. The exchange runs on a thread of its own
with deadlines on every wait: a panel that never answers is a panel that
has died, and a dead panel must not take the rack's beat with it.

Whether the file was *wanted* is still the panel's word alone: the relay
only carries bytes, and the panel's own `file_wanted` verdict — `.clap`
yes, anything else no — is asked on the panel's thread at the moment of
drop, exactly as on native X11. The property stands guarded by a permanent
live test, `a_file_dropped_on_a_nested_panel_lands_in_its_rack`: a file
relayed onto a nested panel ends up named in that rack's saved document.

One gap is left standing on purpose: when frost itself runs on Wayland,
editor frames are raw-Xlib windows pumped by `x11::Service`, and that loop
does not yet read `XdndPosition`/`XdndDrop` traffic at all; those frames
still refuse drops the way they always did. The relay exists for the
supported X11 mode (`WAYLAND_DISPLAY` unset), where frost's winit loop
delivers the drop to `Windows::event` and the relay takes it from there.

## 7. A rack inside a rack gives its cards their own windows too

Open a card inside a nested rack and the Windows door says *no*:
`rack_window_input::open_frame` and its window-procedure friends are Win32
doors, macOS keeps its own frames module, and on Linux the hosted frames
module was a stub — the click fell back to the parameter overlay with the
sentence saying so, because no window could be made. (Until §5 landed no
one ever reached this far: the nested panel itself was the purple window.)

The X11 world already had the right door in the rack: the editor loop
(`x11::Service`) the standalone uses when frost's own loop does not speak
X11 — a thread with its own Xlib connection that makes top-level frames,
publishes the plugin's size hints, pumps their events, fills the editor
child at every configure, and tells the rack over a channel what the
window manager did. A hosted rack cannot pump its own frames from the
panel's thread (that thread is baseview's window thread, and a second X
loop there would compete with the first for the connection), so the Linux
hosted frames module drives exactly that loop.

The rhythm is the only difference from Windows, and the code says so:
making a Win32 frame is a call, so `open` answers with a window; making an
X11 frame is a conversation, so a click *asks*, the frame appears a beat or
two later out of the panel's steady beat, and a refusal — the loop unable
to start, a plugin refusing the embed — arrives the same late way. The
canvas gives late refusals exactly what instant ones get everywhere: the
parameter overlay and the message naming the stand-in. Renames travel to
title bars (`XStoreName`), the plugin's shape demands reach the window
manager as the same hints §2 describes, a frame closed at its title bar
closes its editor through the host, and the resting rectangle is written
once per drag — a configure event that stops repeating is the window
manager saying the operator let go.

The same drop gap as §6's last paragraph applies here: these frames are
pumped by the raw-Xlib loop, which does not read XDND traffic, so files
still land only where §6's relay reaches — frost's own frames.

One permanent live test guards the door: `a_hosted_card_comes_back_a_window_that_paints`
puts a plugin on a card of a hosted rack, clicks, and reads the pixels of
the window that comes back — the same colour-count proof the nested panel
test makes.

## 8. The two upstream fixes that retire this behavior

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
