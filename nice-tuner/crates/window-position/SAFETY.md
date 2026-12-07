# Windows placement and sizing boundary

The `unsafe` feature enables the native implementation on Windows only. Without
it, this crate forbids unsafe code and exposes no native placement operations.
nice-tuner forwards its identically named feature, while always denying unsafe
code in the app. Review date: 2026-12-02.

The placement methods (`native.rs`) accept `HasWindowHandle`, obtain a borrowed
Win32 handle for one synchronous call, and never cache a raw HWND or expose
integer constructors. They do not own or destroy the window. The caller should
use its window UI thread to avoid cross-thread window-message blocking.
nice-tuner obtains a fresh handle from baseview on each placement/read
operation.

The sizing lock (`sizing.rs`) is the one exception to borrowing:
`lock_ratio` installs a window subclass that lives until `unlock` or window
death, and its procedure reads a process-global `HWND -> ratio` table. The
stored keys are integers, never handles anything dereferences; a subclass
only ever runs on its own window's UI thread while that window exists, and
`RemoveWindowSubclass` is called with the same static procedure and id that
installed it. nice-plugin unlocks in its window's `Drop`, before the native
window is destroyed, so a reused HWND number cannot inherit a stale lock.

The unsafe operations are limited to:

- `GetWindowRect`: writes into one initialized, aligned, live `RECT`.
- `SystemParametersInfoW`: only `SPI_GETWORKAREA`, with one writable `RECT` and
  the documented zero values for the unused arguments. No settings are changed.
- `MonitorFromPoint`: takes a `POINT` by value. The returned monitor handle is
  only compared with zero, not dereferenced or retained.
- `SetWindowPos`: uses the borrowed HWND and integer coordinates. Flags preserve
  size, activation and Z-order; ignored dimensions and insert-after are zero.
  The operation does not receive or retain a Rust pointer.
- `SetWindowSubclass` / `RemoveWindowSubclass` / `DefSubclassProc`: the
  subclass procedure is a static function with no captured state, matching the
  documented `SUBCLASSPROC` ABI, and is identified by a constant id. The
  `WM_SIZING` rectangle it edits is the writable pointer the system supplies
  for that message only; it is neither retained nor freed. `DefSubclassProc`
  forwards the original parameters. The subclassing functions have shipped in
  comctl32 since version 4.71, so no activation-context manifest is required.
- `GetClientRect` and `GetDpiForWindow`: reads through one initialized `RECT`
  and a scalar query on the live window.
- `RedrawWindow`: whole-client-area repaint (`RDW_INVALIDATE | RDW_UPDATENOW |
  RDW_NOERASE`) with a null rectangle pointer and a zero by-value `HRGN`; it
  delivers the paint synchronously on the calling (UI) thread and receives no
  Rust pointer.

Failures become `std::io::Error`. Native invalid-handle behavior is delegated to
Win32. Pointer and struct contracts were checked against Microsoft's API docs:
[GetWindowRect](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowrect),
[SystemParametersInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow),
[MonitorFromPoint](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-monitorfrompoint),
[SetWindowPos](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowpos),
[WM_SIZING](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-sizing),
[SetWindowSubclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass).

Position arithmetic uses `i64` intermediates and checked conversion/addition to
avoid overflow from saved coordinates. Invalid rectangles are rejected. Tests
cover centering on a negative-coordinate monitor, oversized windows, extreme
coordinates and malformed rectangles. Restoring a saved position retains the
existing policy of checking one point in its title bar against live monitors.
The drag clamp (`sizing_drag_rect`) is pure, covers every dragged border and
corner, anchoring, horizontal centering for top and bottom drags, the client
minimum and its ratio, and rejects unknown edges, bad ratios and overflowing
rects; the wrapper's nine tests pass on macOS and Windows.

The wrapper and complete standalone app cross-compile for x86_64 Windows/MSVC
with placement enabled and disabled. The wrapper's geometry tests pass on
macOS, and strict Windows-target Clippy checks pass for all wrapper targets.
Visual positioning, monitor unplugging and DPI behavior still need a real
Windows session. The interactive drag lock additionally needs a real Windows
session: unit tests cover the rectangle math, not the message loop. Source
review and tests do not constitute a formal proof or independent audit.
