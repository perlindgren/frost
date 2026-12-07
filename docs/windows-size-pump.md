# The size pump: why a Windows drag no longer shows a stale frame

> Written 2026-12-02, after the fill-lag hunt. The rack and the standalone
> editors still showed, during a border drag, a strip of the window where
> the old picture was being stretched to the new rectangle — "the size is
> changed first, and the added area is filled with the background, the next
> frame it is filled with our drawing". The screen probe (BitBlt of the
> composited screen during scripted drags) confirmed the mechanism
> exactly: the new rectangle is live on screen before any drawing of the
> new size can reach the display, and the compositor fills it by scaling
> whatever was presented last. No amount of fast drawing fixes that,
> because it is a compositing-order problem, not a drawing-speed one.

## The reversal

Windows' `DefWindowProc` sizing loop (`WM_ENTERSIZEMOVE` … `WM_EXITSIZEMOVE`)
applies every proposed rectangle the moment the mouse moves. The pump stops
asking who draws fastest and changes who waits: a subclass of the window
procedure answers `WM_WINDOWPOSCHANGING` — the last message before a
rectangle becomes real — by handing the window's owner the client size the
message is about to apply. The owner resizes its swap chain, draws, and
presents, synchronously, inside the message. When the rectangle then lands
on screen, the most recent presented picture already *is* that rectangle;
the compositor's scaling has nothing to show.

If drawing at the proposed size takes longer than the mouse takes to move
again, the present's pacing blocks the sizing loop itself and the window
trails the cursor — the macOS behaviour, reached from the other side.

macOS does exactly this by design: AppKit draws a resized view before
showing it. The in-flight picture on macOS is the window trailing the
cursor by a frame of real content, never a stretched fake.

## Where it lives

- `src/backend/size_pump.rs` (frost): the table, the subclass procedure,
  the messages. It keeps no drawing knowledge: one callback per window,
  called between `WM_ENTERSIZEMOVE` and `WM_EXITSIZEMOVE` — and, for a
  child window that runs no loop of its own, for every proposal its host
  lays on it.
- `Frost::attach_window` arms it for every windowed frost app (the rack's
  own window); the callback adopts the size, rebuilds the chain
  (`resize_if_changed("drag lead")`) and presents through the ordinary
  `render()`.
- `frost::embedded::attach_size_pump` arms it for a guest engine on a
  window frost did not create. `nice-plugin` calls it from `spawn_engine`
  with the engine's boxed address as context (`Engine::drop` disarms —
  device-lost rebuild included). Standalone plugin windows on Windows are
  pumped by their own sizing loop; a child window — a panel inside a
  host — runs no sizing loop of its own, so it answers *every* resize
  proposal instead: the host's layout calls are its sizing loop, at the
  same rate, and they arrive as the same message.
- Rack editor *frames* (the winit windows hosting plugin child windows)
  have no frost engine of their own — their content is the plugin's child
  GUI — so they pump the child: `fill_ahead` (nice-rack) is armed on the
  frame and `MoveWindow`s the baseview child to the proposed size before
  the frame's rectangle shows. The child is a pumped child too, and its
  own `WM_WINDOWPOSCHANGING` calls `pump_guest` — so the draw-ahead runs
  the whole chain, frame → child → plugin, and by the time any rectangle
  reaches the screen the plugin has drawn at it. `fill_plugin_child`, the
  same fill on the frame's `Resized`, stays as the at-rest fill:
  programmatic resizes have no drag to run ahead of.

## Why re-entering the app inside a message is sound here

The callback runs on the window's own UI thread, inside its window
procedure, while the system's sizing loop is running. Nothing of the
engine is borrowed at that moment: winit/baseview borrow the handler
while a dispatch is calling into it, and the sizing loop is entered by
`DefWindowProc` from a dispatch whose handler call has already returned;
the handler itself never pumps messages, so it cannot invite a second
dispatch inside itself. It is the same re-entrancy that answers `WM_PAINT`
with a draw, and the same fact the engine already documents for the other
side of the drag: `about_to_wait` is *not* emitted while a sizing loop
runs (measured: zero hook calls across sixty dragged frames; the engine's
`service` path carries the idle hook for exactly that reason), so a pump
driven only by the event loop would drive nothing.

## What it does not change

- Programmatic resizes (a DAW moving a plugin panel, a snap, a maximize):
  no `WM_SIZING`, no sizing loop — the pump is disarmed and everything
  behaves as before.
- The final geometry: the negotiation still decides the size of record.
  What has changed is where the ratio is enforced: the rack now asks the
  plugin what shape it insists on (`LiveSession::editor_shape` — a pure
  trio of `adjust_size` probes, invisible to the plugin) and installs the
  answer as a `WM_SIZING` ratio lock on the editor frame itself
  (`window_position::lock_ratio`, the same clamp the standalone plugin
  carries). The drag itself then never leaves the plugin's shape, so the
  release agreement confirms the size the cursor already reached instead
  of snapping back to it.

## And what the pump made visible: the negotiation fight

With the hosted editor drawing each proposed size as it arrived, the
remaining flicker stayed exactly as bad — and the trace said why. Per
drag step: the sizing loop proposes 935, the pump draws 935, then the
rack's `Resized` arm asks the plugin `adjust_size`, gets the plugin's
last-agreed size back (899 — its acceptance is a round trip behind the
drag), and `request_inner_size(899)` snaps the frame back. Sixty steps,
sixty snaps: the flicker was never only the compositor. So the rack
stands the negotiation down while `is_sizing` says the loop holds the
frame — mid-drag the cursor is the authority and the pump draws for it —
and the frame is agreed with its plugin once after the release
(`settle_drags`, run from the per-frame pass; a drag's last `Resized`
arrives while the loop still holds the frame, so the flag, not the last
event, is what settles it).

Measured after (trace, 60-step scripted drag of the Nice Echo editor
frame inside the rack): the pump pairs grow monotonically with the
cursor — 915, 931, 957 … 1379, every one drawn (`pump_guest … drew`,
~8 ms, `fill_ahead … moved=true`) with no snap-back interleaved; one
final agreement arrives 0.12 s after release, at the size the plugin
insists on. A right-edge-only drag of a fixed-ratio editor still ended at
its starting size after that release agreement — the plugin's ratio makes
a width-only change illegal, and only the drag lock (`WM_SIZING`) can make
such a drag grow diagonally instead. That lock now rides every editor
frame whose plugin reports a ratio (see above), so the clamp happens while
the loop proposes each rectangle rather than after the release. Verified by
hand on the locked build (2026-12-02): the hosted editor's border tracks the
cursor diagonally on the plugin's shape, and the release agreement confirms
the size the cursor reached instead of snapping to it.

## Known edges

### The frame's clamp is probed once

The frame's clamp is probed once, when the editor opens. A plugin that
changes the shape it insists on later — nice-echo stops preserving the
ratio while its panel is maximized (`resize_hint` answers `editor_maximized`)
— keeps the clamp it was opened with until the frame is reopened. The
standalone window re-arms its lock on every resize (`update_drag_lock`); the
rack could close the gap by re-probing `editor_shape` on
`EditorEvent::Resize`, which is exactly the beat the plugin itself asks for
a new size. `lock_ratio` is built for it: calling it again only updates the
stored ratio. Accepted as-is (2026-12-02): a plugin is either freely
resizable or aspect-locked and does not switch mid-session, and a reopened
frame probes again.

### The leading border strip can show the background for a step

On a standalone window's *enlarging* drag, a few pixels at the grabbed
border itself can show the window background for one step before the
plugin's picture lands. Interior content cannot show it — every interior
pixel already holds last step's present — so what escapes is only the
newly-exposed strip, exactly where the cursor is, for one present. The
pump draws the proposed size synchronously, so seeing the strip means the
present arrived a beat after DWM exposed the new edge; a debug build, with
an unoptimized swap-chain resize and panel rebuild, is where it was seen
(nice-tuner standalone, 2026-12-03, with the ratio lock active — the drag
itself tracked the cursor, which is the lock's job, not the pump's). Not
measured in a release build, and accepted as-is by the user who saw it
("no huge flickering, just at the border"): the strip is one present of
background at the very edge, and the fix for the lagging present is the
draw being fast, which is what the profile's `drag lead` steps already
measure.

## Measuring it

The trace lines this file quotes (`frame pump armed`, `editor shape for`,
`ratio lock`, `fill_ahead`, `pump_guest`) compile only with the writing
crate's `trace` feature — `cargo build --release -p nice-rack-standalone
--features nice-rack/trace`, and for the plugin's own lines a plugin build
with `--features nice-plugin/trace` — and write only while `NICE_TRACE`
names a file. An ordinary build contains neither the writes nor the
formatting: the hot pump callbacks (`fill_ahead`, `pump_guest`) carry no
instrumentation at all, and the one frame that skips a redundant second
draw per step is `painted_by_pump` (`src/backend/app.rs`,
`nice-plugin/src/window.rs`).

The screen probe in `%TEMP%\opencode\strip_probe.cs` (real mouse drag on
a grabbed border/corner + BitBlt sampling of the composited screen) is
the instrument: it classifies every sampled frame as drawn content or
bare fill, and the new-area probes distinguish the fresh-black chain
image, the old-frame stretch, and real content. A pumped drag should show
content tracking the border from the first sample; a run with the pump
disabled by construction shows the stretched-edge frames again.

First run against the pump (rack window, 80 steps × 6 px every 8 ms,
`FROST_PROFILE` on): 320 composited samples during the drag, none bare;
the profile's rebuild why-tags read `drag lead` + `suboptimal` per drag
step — the pump's rebuild, then the driver's own post-resize reconfigure —
and the old `landing`/`resized` rebuild pair that used to chase every
step is gone. (`landing` was the truth check inside `render()` reading
the window's still-old rectangle during `WM_WINDOWPOSCHANGING` and
correcting the record back; `pump_px` is how it now recognises a pump
running ahead of the rectangle instead of fighting it.)
