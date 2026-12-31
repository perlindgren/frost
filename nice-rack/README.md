# nice-rack

For the integrated Windows/Baseview changes and macOS/Windows test commands, see
[the migration notes](../docs/rack-baseview-migration.md).

An in-process CLAP audio-effects chain, in two bodies. The application is a
standalone frost window for it; the same crate also builds one CLAP and one VST3
that *are* a chain, so a DAW or another rack loads a rack the way it loads an echo.
The GUI flows left to right through serial stages, with parallel branches stacked
vertically. VST3 hosting remains a future step.

## Run

```sh
cargo run -p nice-rack-standalone --release
```

The chain as a plugin of its own takes the bundler, like every other member:

```sh
cargo xtask bundle nice-rack --release
```

That yields `target/bundled/Nice Rack.clap` and `Nice Rack.vst3` from the `cdylib`
this crate builds beside its library. `tests/rack_clap.rs` loads that bundle by
path: it asks which layouts the rack advertises, plays blocks on a worker thread
while the main thread pumps, and checks that an empty rack is a wire the host can
hear, that a chain comes back down when the host stops, and that the state a host
keeps is the rack's own picture, worn again by the next instance. The layouts are
all four pairs — mono/mono, mono/stereo, stereo/stereo, stereo/mono, the matched
pairs where a one-handed bus question finds them — and an instance nobody selected
wears the first: as a plugin the rack opens one channel each way, the width it can
always be wired at, and either hand widens from the settings.

Those two rows are also said where a holder can hear them: three hidden,
non-automatable parameters — the input width, the output width, and a revision
that moves when the document moves — read by an ordinary parameter query. A rack
holding a rack asks on its own beat, and follows what it hears: the card is asked
to wear the pair the inner rack named, the plan is asked what it can wire, and the
sentence that lands on the canvas names the card and what it moved to, exactly as
a drop's does. A jack a caller selected is not something the rack takes back, so
what moves is the wiring between the jacks, and a narrower channel is carried on
the pair it promised. A refusal is said once: a rack follows each announcement,
not each quarter second.

Asked for a panel, the bundle opens this crate's own canvas — the arrangement under
*Main view* below — drawn inside the window the host lends, resizeable either way
because the rack has never claimed a size below which it stops working. A hosted
rack speaks on that canvas rather than in a title bar it does not own, and every
edit made there reaches the state the host saves. On Windows and macOS, a click
on a card opens that card's editor in a window of its own, titled with
the card's name, moveable, resizable, closable, and owned by the host's own
top-level window — which the panel names from the window baseview gave it when
the panel spawned, weakly, so the moment the host takes that window back the
rack knows it has no ancestry to name — so the card's window minimises with the
picture it belongs to and never outlives the panel that made it. There is no
`winit` loop in a hosted rack to ask for such a frame, so it is plain
window-manager furniture: the editor seats through the same embed door the
standalone uses, the frame fills with the editor the moment its own resize
message arrives, and once a drag comes to rest the plugin is asked what shape
that size may be and the frame snaps to the answer — a plugin that clings to a
ratio gets it. Closing the window at its title bar takes the editor down
through the plugin rather than leaving it pointing at a dead child; a rename at
the canvas renames the title bar; a card struck from the roster takes its
window down; and a window at rest has its rectangle remembered, so it stands
where the operator left it the next time. Where no window can be opened — a
plugin that refuses the embed, or a platform whose frame doors are not built —
the click answers with the parameter overlay instead, and the sentence says
what stands in for what. On macOS, the render bars include CPU work reported
by Nice editors inside a nested Rack, sampled over the parent Rack's frame
interval. DSP time is measured by the audio graph and stays on the DSP bar.
A file drag works the same
way at either nesting depth: the host's window is the one the shell talks to, so
baseview parses the drag, the panel says whether it can load the file, and the rack
is told what landed — a card dropped on an inner rack's canvas lands in that inner
rack. Its position comes from the drag rather than from a window query, since an
embedded panel has no window of its own to ask.

This branch continues the in-process baseline. The macOS threading measurements
and isolation limitations are recorded in
[macOS plugin threading findings](../docs/macos-plugin-threading-findings.md).
The experimental implementation and benchmarks are preserved separately on
`codex/rack-process-isolation`; they are not part of this baseline.

The small `crates/window-input` wrapper reads the macOS and Windows cursor during
OS file drags, which winit 0.30 does not include in its drop events. Its native
access is documented in its SAFETY.md.

On Linux, drops arrive through winit under X11. winit 0.30 has no Wayland
file-drop support, so under Wayland the standalone receives the compositor's
data-device messages directly (`src/backend/wayland_drop.rs`) and feeds the
same drop path as X11. The module is written to be deleted once winit 0.31
ships native Wayland drag-and-drop.

Editors on Linux arrive through X11 too, for a different reason. The plugin
side implements the X11, Cocoa and Win32 embedding APIs only, so handing it a
Wayland window makes it refuse the attach and no editor opens. The CLAP ABI
does name a `"wayland"` window API, but its window-handle union carries no
Wayland member, so there is nothing to hand a plugin even where one asks —
whatever the host wanted. So when the rack window is a Wayland window, each
editor
window is instead built on a second winit event loop pinned to X11
(`src/editors/x11.rs`) and the plugin is given that Xlib handle through the
same attach path that already works under native X11. The editor windows are
XWayland windows; on a fractional-scaling desktop KDE scales them by
rasterising, not natively. Like the drop module, this file is written to be
deleted once plugins attach natively.

The small `crates/standalone` executable is the native-loading trust boundary.
The nice-rack application library denies unsafe code; the executable makes the
single unsafe call needed to load the operator's selected native CLAP entry.
Dropping a plugin runs native code in this process. It does not provide crash
isolation or make an arbitrary third-party plugin safe.

## Main view

- Drop a `.clap` file or macOS `.clap` bundle onto the window to add an effect.
  If the entry contains multiple classes, a selector asks which one to add.
- Drop above or below a card to create a parallel branch; drop to its left or
  right to create a serial stage. The same placement rules apply to files from
  the desktop and cards dragged within the rack. Insertion markers preview the
  routing. Parallel outputs sum at unity gain.
- Dragging near an edge scrolls the rack. The wheel scrolls vertically; hold
  Shift to scroll horizontally.
- Click a card's × to remove it. Graph edits rebuild through the same stop and
  state-preservation path as device changes. Other edits are disabled while a
  reconfiguration is pending. A failed edit restores the previous chain.
- Hover a card for name, vendor, version, description, channel counts and path.
- Click a card to open its native editor in a separate rack-owned window. When
  no supported embedded editor exists, a frost overlay exposes the plugin's
  parameters. Drag the sliders, scroll for more controls, and close with × or
  Escape. A drag beyond five logical points moves the card instead of opening it.
- Double-click either gain value in normal mode to reset that trim to 0 dB
  (unity). A single click still opens its numeric editor. Each corner shows
  its trim to one decimal; at unity the box and its value are both gone,
  and a drag on the meter's track brings them back — through unity and all
  — until it releases there. The corner's place stays the click target for
  that wire's gain either way.
- Every wire carries a peak-hold meter: collapsed to a stub box on the cable,
  expanded by a click into the full track that doubles as its gain slider.
  The stub wears the wire's colour at rest, turns green once the level passes
  the meter gate (Settings), and goes red at a clip.
- A clip is held, not sampled — on a meter reading plain, which is every
  meter until you switch it hot (below). A plain meter that reads over
  0 dBFS stays red after its marker falls, and keeps its stub red, until a
  click clears it — in a rack, the meter that caught the clip is rarely the
  one you are watching.
- The click is the read. A deliberate click acknowledges from wherever it
  lands, red or not, and then follows where the acknowledged clip's signal
  went: its own chain onwards, onto the trunk where its lane ends, and into
  every lane leaving that trunk. The reds the clip caused clear with it,
  wherever they sit. The only thing that keeps a meter red against your click
  is a clip that is still live — it re-latches the same beat.
- Over 0 dBFS is legal between cards: the rack clamps nothing, and a hot
  reading inside the rack is a measurement, not a fault — useful exactly when
  a trim is driving a card's modeled stages over full scale on purpose. The
  red that costs is the one leaving OUT, where a converter downstream answers
  for it.
- **Double-click a meter's face** — the stub box, or the open track around
  it — to run that meter **hot**. A hot meter keeps the exact column it
  always had and folds it at full scale: −48…0 dBFS in the bottom half,
  0…+24 dBFS (the same overshoot budget its trim can ask for) in the top.
  The 0 dBFS line therefore stands on the centre line, where the stub box
  hangs — marked like any other six, at the ordinary width and in the ordinary
  colour. The mode leaves the divisions alone apart from their colour: only the
  marks above full scale — the overshoot it exists to read — go red. Past 0 dBFS
  the bar reads on: the part of it above the 0 dBFS line, and the peak marker
  standing there, are drawn red where a plain meter's column stops, and that red
  walks back down the column with the drive that made it — an overshoot your trim
  asked for is a reading, not a report. The stub and the number brighten live
  past 0 dBFS the way a plain meter's do on the way up, and the ground the column
  stands on is the one face that keeps the colour it has at rest. Red that *stays*
  means a report, and this mode reports only past +24 dB: there the bar, the peak
  line, the stub, the number and the ground go red together and stand until you
  click them away. A folded meter is nothing but its stub box, so that box always
  wears a red frame; an open one marks the mode with red on the stub's own edges
  beside the column instead, at exactly the width and height those edges already
  have. The gain box is framed in red whenever it is drawn at all. The mode is
  saved with
  the rack beside the trim and the phase, and a double-click back (or Ctrl-Z)
  returns the meter to reading plain.
- Right-click either meter beside a card, expanded or minimized, to toggle
  **bypass**. Both meters collapse and an amber wire goes up from the input,
  across above the card, and down to the output. The short leads into the card
  and the gain readouts disappear. Bypass keeps the processor running on actual
  input while discarding its wet output. It skips both gain trims, passing unity
  dry audio with the card's latency preserved for parallel
  alignment. The previous trims and cable breaks return when bypass is removed.
- Right-click the **card body** to toggle **pause**. A paused card is dimmed and
  marked PAUSED in its status line, keeping its name. Both gain readouts and
  gain handles are hidden and inactive; the saved trims return on resume. Its
  processor is not called and its output signal and output meter are zero,
  including any previous tail. Pause and bypass are separate:
  enabling bypass around a paused plugin passes dry audio; removing bypass
  returns to silence until the card is resumed. Its utilization bar immediately
  removes the added DSP segment while keeping incoming usage; hovering reports
  DSP 0.0% and separately identifies any remaining rack overhead.
  Both switches are saved with
  the rack. Right-clicking bare cable still toggles its existing wire break.
- Right-click the wire or meter leaving IN to break the capture feed to all
  branches. The IN meter keeps showing the source; downstream input meters
  read silence. Right-click again to reconnect. This jack switch is session-only.
- Input and output RMS/peak-hold meters sit at the bottom.
- Every effect card has its own bottom-edge audio-budget meter. Muted purple
  fills from the left for time already spent before that card; green adds that
  card's contribution. It turns amber from 85% and red at 100%; a red end marker
  holds a detected overrun briefly. Hover over the line for the percentage split.
  The full card width is one actual audio block's deadline (`frames / sample rate`),
  including short blocks. This is live processing time, not plugin latency in
  samples or total machine CPU usage. Routing, trims and wire meters belong to
  each card's measured cost; the incoming portion includes earlier graph work.
  Parallel branches execute on the same audio thread, so already-executed peers
  count toward the budget too. Device transport and work outside graph execution
  are excluded. Readings are gently smoothed and clear when audio stops.


The first version accepts effects with one mono/stereo main bus in each direction.
Each of the rack's two ends takes the width the Audio settings choose for it.
Explicit channel-map nodes duplicate mono into stereo or average stereo into mono
as required between plugin buses, and they stand only where the rack may convert:
at its own two jacks, at the head of a branch splitting off a wider wire, and on
the wire a card's own record asks folded — which is what a drop that could not
otherwise be wired now writes, and what the circle drawn on that wire is the
answer to. Anywhere else a wire is one conductor the operator can see, so the
disagreement is answered in words, naming the card and both widths, and the rack
keeps the arrangement it had. No limiter or mixer gain normalization is inserted.
See [graph-editing.md](docs/graph-editing.md), *Width folds*.

## Audio settings

The upper-right cog opens the exact `nice-common::ui::AudioPanel` used by
nice-tuner/nice-nam. Its selected backend, devices, input channel, output route,
separate rates and separate buffer sizes dictate the streams. Apply opens the
requested configuration asynchronously and preserves supported plugin state.
Settings are written to `nice-rack-settings.ron` in the working directory for
direct executable launches. To use the same directory with the macOS bundle:

```sh
open -W --env "NICE_STANDALONE_DATA_DIR=$PWD" target/macos-apps/nice-rack.app
```

Without that variable the bundle uses `~/Library/Application Support/Nice/`.
Window geometry is saved independently. Missing settings boot silently.

A left-click on the `IN` or `OUT` card opens the same panel about that card's
side of the route — the capture or the playback — and leaves the application's
own rows to the cog. On Windows a card opens the whole panel instead, because
the two halves are not two decisions there: see the next paragraph.

Two different things sit behind that cog, and only one of them belongs to the rack.
The rows the shared page brings are the machine's audio: the driver, the devices,
the channels, the rates and the buffers a stream is opened with. Below them ride
the rows the rack contributes — the meter gate, and the widths of the rack's two
ends when it is hosted — which are settings of the rack's own document and travel
in its file rather than in the machine's.

A rack standing inside a host does not own the machine's audio: the driver is
whatever the host is, the devices are the host's, and so are the rate and the
block. Every settings click there opens `PageScope::Preferences` instead — the
rack's own rows, no device rows, and no Apply button, which would ask for a stream
this page has no rows to describe. That page is where a hosted rack's `IN` and `OUT`
widths are chosen, and `Route::of_hosted` is the only place those two fields are
read; a rack that opened devices is asked for neither width, because one capture
channel is a fact about a capture device and the playback width is how many channels
its chosen route carries. The pair chosen there is also the pair the plugin presents
at its CLAP ports — the four layouts above are every pair there is to choose — so a
holder that selects the rack's config wires it at what the operator named, and a
rack whose cog was never turned sits at mono/mono in the DAW and in the cog alike.

Which transports exist is the platform's, and the panel's backend row is where
that shows. On Windows the row offers `ASIO` and `no audio (dummy)` and nothing
else, and what Apply opens is `nice_common::asio_io`: one ASIO driver carrying
both directions on one clock, its callbacks on the driver's own thread. There is
no WASAPI stream there to fall back to — `nice-common` declares no cpal on
Windows at all, so nothing in this build could open one — and a settings file
naming the retired `wasapi` or `auto` key is refused in words rather than opened
on a host nobody chose. On macOS the row offers the system default and macOS
Core Audio, and the transport is the two cpal streams, one per direction. On
Linux the same panel also offers named JACK ports: the rack registers one
`input` and one `left` port under its own client and connects them to the
selected JACK source and destination, or a `right` port as well when a second,
different destination is selected. A single destination carries the mono average
because JACK ports are mono; the pair carries the true stereo graph output. The
server's sample rate and quantum govern both directions, and the rack requests
its buffer size from the offered quanta. The rack never offers its own audio
ports to itself. The existing tuner/NAM JACK implementations are unchanged.
Whichever backend is open, capture selects the configured physical mono channel
and duplicates it into the rack input. The processed stereo signal is routed to
the selected output pair, or averaged if a mono destination was explicitly
selected. Stereo resampling uses one shared clock and interpolation phase for
both channels.

The standalone settings include a vector of plugin instances: stable instance ID,
serial/parallel stage, entry path, class ID, native serialized state (when CLAP
state is supported), and editor position/size. Duplicate instances remain
independent. New and dirty instances are captured on the save interval; clean
instances are not periodically serialized. Editor close saves cached state, and
application shutdown captures pending changes. Unchanged records do not rewrite
the file. Saved entries are loaded again on launch and must remain trusted native code. A missing/unloadable entry reports
an error rather than silently overwriting the saved rack.

Editor positions use physical screen coordinates; content sizes use logical
points. Positions stranded on disconnected displays are discarded. Editors close
before graph replacement and do not stop audio when closed normally.
Floating-only editors currently use generic controls instead; their
window placement cannot be managed through this embedded-window path. Plugins
requiring timer/FD host extensions need further integration. Native editor
placement still needs desktop verification.

Separate rack document files, instruments/MIDI and sidechains remain future work.
The shared hosting adapter is reused by the rack's own plugin body (`src/body.rs`),
which runs a chain of cards on the host's clock; what it does not do is open the
canvas, so editor-window events still arrive only through the standalone frost
event loop.

## Shutdown and recovery

Device callbacks only transport samples through bounded queues. A dedicated DSP
worker owns the processing endpoint and polls even when capture supplies no data.
It can therefore stop and return the graph after a device stops calling back.
Native activation, state I/O, deactivation and instance destruction stay on the
main thread. Stream destruction and reopening happen away from GUI rendering.

Native stream errors and stalled input/output callbacks trigger bounded recovery.
The rack retains the graph and supported plugin state, closes old streams before
reopening, and tries the saved configuration again. Repeated failure leaves audio
stopped and allows a manual Apply retry. Failure to apply a new configuration
attempts rollback to the previous configuration. Errors retain the system's
message and device context. The window closes after the DSP owner has stopped;
cleanup does not require another device callback.

This handles device loss, not an arbitrary native plugin hanging forever inside
process or corrupting the host. In-process hosting cannot forcibly terminate a
hung plugin safely. Plugins without the state extension currently return to their
defaults when instances are replaced. Graph edits can cause a short interruption;
there is no crossfade or seamless live graph swap yet.

## Validation

See the [Nice plugin test automation plan](../docs/nice-test-automation.md)
for proposed generated audio, DSP timing, and native editor coverage.

```sh
cargo test -p nice-rack -p nice-rack-engine
cargo test -p nice-common --features audio-io,ui
cargo build -p nice-tuner --lib
NICE_RACK_TEST_CLAP="$PWD/target/debug/libnice_tuner.dylib" \
  cargo test -p nice-rack-standalone --test recovery -- --ignored
```

The opt-in integration uses this repository's own freshly built plugin. It checks
native processing and retirement without more capture callbacks, plus add/reorder/
remove controller behavior without opening devices or a GPU window. It does not
replace desktop drag/drop and hardware listening checks.

The same opt-in run on Windows, in PowerShell. The first line writes the `.dll`
the variable names:

```powershell
cargo build -p nice-tuner --lib
$env:NICE_RACK_TEST_CLAP = "$PWD\target\debug\nice_tuner.dll"
cargo test -p nice-clap-host --test tuner_roundtrip -- --ignored
cargo test -p nice-rack-standalone --test recovery -- --ignored
cargo test -p nice-rack --lib -- --ignored `
  runtime::tests::a_dropped_plugin_is_saved_before_audio_has_ever_run `
  runtime::tests::a_refused_opening_keeps_the_chain_it_was_started_with
```

Twelve rack tests stand aside, thirteen where the X11 editor path builds. Eight
wait on that variable; two of them also open this machine's real audio devices,
so they stay a deliberate run rather than a line in a script. One of the eight,
`runtime::tests::a_rack_holding_a_rack_is_a_wire_the_holder_keeps`, wants the
variable to name *this rack's* export rather than any plugin's: that one is the
rack inside a rack, two copies of one crate in one process, reading back the
state its holder kept as its own picture. Two are statements about one wide export
and one narrow one: `NICE_RACK_TEST_CLAP_WIDE` names a stereo-in, stereo-out
bundle and `NICE_RACK_TEST_CLAP_NARROW` a single-input one, and the repository's
`Nice Pi-Fase` (or `Nice Gate`) and `Nice NAM` serve. Those two are the halves of
one law — a stereo card feeding a mono one is refused mid-chain, and seated
wearing a fold when the rack's file asks — so they are worth running together.
Two more want the plural `NICE_RACK_TEST_CLAPS` and a desktop to open windows on,
which is a live X server where X11 is what makes one.

Nine stood aside when that census was first written, and all nine passed on the
Linux machine this mono rework was made on, under a headless X server, the two
device tests included. The ones that have joined since have not been run there,
and that sentence says nothing about them. What none of the eleven are is a
cover for the rest: the rack's other tests — 194 in the library — run in
`.githooks/pre-push`, on the machine doing the pushing, as the gate has run
them on both runners since pull request 31.

The UI embeds frost's Fira Code and the same Fluent settings font as nice-tuner.
Distributable packaging must include their existing license notices.

When the main rack window is occluded or minimized, its UI stops drawing.
Audio continues independently, and the event loop services plugin callbacks,
recovery and shutdown on a 20 ms maintenance wake. Restoring the window resumes
rendering. This is an opt-in Frost policy; games keep their existing behavior.

## Graph editing rules

Drag editing uses an explicit serial/parallel routing expression. Left/right
inserts in series; above/below creates a local fork around the targeted plugin.
Moving a plugin closes its old position, then collapses empty and redundant
split/join groups. The audio graph and the structural canvas use this same
expression, including nested independent branches. Both internal drags and CLAP
file drops use the same target resolver. A drop whose card cannot take the wire
it lands on is seated wearing a fold rather than refused: the card's record writes
`fold: true`, the engine converts that one wire, and the caption says which card
and both widths. The wish belongs to the card, so it travels with a drag and dies
with a removal, and it never buys a conversion for a neighbouring card. See
[graph-editing.md](docs/graph-editing.md)
for the operations, normalization rules, complete worked sequence, width folds and
RON compatibility behavior.

## Persistence boundaries

`src/persistence.rs` owns the save interval and the last successfully written
rack preferences. `Runtime` assembles the document and asks `LiveSession` for
native plugin state. Editor-close and generic-overlay-close paths save cached
plugin bytes without invoking every plugin's state callback. Capture attempts
advance the retry deadline before calling plugins, including on failure.

Autosave captures only new or dirty plugin instances. The two-second interval
coalesces pending saves; it does not trigger periodic state serialization for
clean plugins. Plugin dirty callbacks, parameter-value events and host parameter
edits trigger capture. Recovery may still explicitly snapshot a stopped graph.

NAM uses a hidden, non-automatable `asset_revision` parameter to notify the host
when its persisted model path, cabinet path or gate changes. The paths remain
private instance state; the revision has no DSP effect. This works around the
absence of a direct non-parameter dirty-notification method in nice-plug 0.4.2's
public `GuiContext`, without changing dependency sources. Third-party plugins
must report state changes through the CLAP state/parameter contracts too.

This separation does not itself make plugin callbacks or file writes
asynchronous. Native state callbacks remain main-thread operations; moving disk
I/O to a worker and asynchronous device discovery are separate follow-up work.

### Possible suggestion to nice-plug developers

Expose a safe `GuiContext::mark_state_dirty()` method for changes to persisted
non-parameter fields, such as model and cabinet file paths. For CLAP, the wrapper
would deliver `clap_host_state.mark_dirty()` on the host's main thread, arranging
a main-thread callback when the editor runs on a separate thread. Other plugin
formats would use their corresponding supported state-change mechanism. This
would notify the host without serializing or reloading the plugin state, changing
audio parameters, or restarting processing. State remains private to each instance;
the host decides when to request serialization and save its project.

The application-side workaround now implemented in NAM is a hidden,
non-automatable numeric `asset_revision` parameter, changed through the normal
parameter setter whenever a persisted asset path or gate changes. The paths
stay in serialized instance state. This avoids dependency changes, but adds a
parameter solely for notification; a dedicated state-dirty API would express
the intent more clearly. No upstream issue or message has been submitted.

### Processing timing

The card bars show elapsed wall time relative to the actual block budget
(`frames / sample_rate`), including short blocks. Purple is time before a card;
green includes that card's routing, trims, metering and processor. It is not a
processor-only measurement or an operating-system CPU percentage. Parallel
branches are currently processed serially; their elapsed costs accumulate.

Tooltips retain the maximum cumulative budget fraction, maximum cumulative
elapsed time, and count of blocks that exceeded the deadline at that point.
Every observed block contributes, whether or not the editor was reading it.
The maximum fraction and maximum time can belong to different blocks when block
sizes change. Statistics reset when a graph is registered/rebuilt, and remain
available after live readings expire. A deadline overrun here is not proof of an
audible dropout; device buffering and scheduling are separate measurements.

OUT measures the complete graph, including final mixing and output copies,
rather than estimating the total from the last plugin. This also works for an
empty graph. Graph observations include returns caused by processor failures;
invalid buffers rejected before processing are not timed. A failed card has no
completed card observation. Graph timing includes the cost of publishing card
statistics; final graph-statistics publication itself is outside its boundary.

The audio thread reads the monotonic clock and publishes fixed atomic fields.
GUI reads make one attempt and never spin; no allocation, locks or logging are
introduced in processing. Timing remains optional at the engine API: a plan
without `attach_processing_times` performs no timing clock reads. Maxima are
observed worst cases, not guaranteed worst-case execution bounds.

The release-only, ignored `timing_distribution` benchmark in nice-rack-engine
compares timing enabled/disabled at 32, 64 and 128 frames for 1, 5 and 16 cheap
test cards, reporting median, p99 and maximum individual block times. On an
Apple-silicon macOS run, 64-frame/16-card median time was 583 ns disabled and
1166 ns enabled. Maximum observations were 26083 ns and 66292 ns respectively;
these separate-run maxima include scheduling noise and must not be subtracted
to claim instrumentation overhead. Run the benchmark on each deployment platform.

`nice_common::timing` provides a safe every-call recorder with coherent snapshots
for further instrumentation. Standalone transport/resampler timing
and processor-only timing are not yet connected. Frost's existing GUI diagnostics
are unchanged. No third-party sources or versions were changed.

### UI-thread load prototype

The main-view header shows `UI CPU …% · … fps · Late@<Hz> …`, and beside it
`ring …% low …% high …%` and `in …% high …%` while a worker-path transport is
running and `solver … avg ·
… peak` while a hosted plugin answers the solver query:

- **UI CPU** is cumulative user+kernel CPU time for the rack UI thread divided
  by elapsed wall time, sampled twice per second. 100% means one core. Waiting
  for events/presentation does not count as CPU work. The reading includes Rack
  maintenance and third-party plugin callbacks on that thread, not just drawing.
  Plugin worker threads, separate editor threads and GPU work are excluded.
- **fps** is the pace the window actually delivered, over the same half second.
- **Late@<Hz>** estimates missed display-rate slots between Rack process
  callbacks. Winit supplies the current monitor's refresh rate in millihertz;
  exclusive fullscreen uses its selected video mode. The reference is checked
  twice per second, includes fractional rates such as 59.94 Hz, and resets the
  count/timing baseline on display or rate changes. If the rate is unavailable
  or zero, `Late@? —` disables estimation instead of assuming 60 Hz.
  Gaps over 1.5 frame periods count as late, tolerating ordinary pacing jitter:
  at 60 Hz a 33 ms gap adds one missed slot and a 50 ms gap adds two. Intentional
  Rack occlusion/minimization does not add misses. This is a nominal display-rate
  reference, not a hardware presentation/deadline query or audio xrun counter.
  Variable-refresh displays and OS scheduling can differ from that reference.
  GPU waits, scheduling and foreign callbacks can all increase it; it does not
  identify an individual plugin or prove a CPU overload. It neither changes
  redraw scheduling nor introduces an FPS limiter.
- **ring** is the output queue at the end of the DSP chain: frames standing in
  it when the device last came around, and the lowest and highest that margin
  reached in
  the transport's current window, both read as a share of the cushion the
  transport steers toward. A smoothed DSP load can sit idle while one late
  block in a thousand drains this ring toward silence; the low number sees the
  drain before the dropout counters have one to report. The high is the other
  complaint's witness: a fill standing past 100% is the chain running ahead of
  the latency the dial promises, and on the fixed cushion's road it is trimmed
  away and worn as `too late`. The graphed road runs
  the chain inside the device's callback and keeps no such queue, so there the
  field is absent rather than zero.
- **in** is the input queue at the head of the chain: frames the capture
  callback delivered but the chain has not reached, and the highest that
  backlog lately, both read as a share of the allowance the transport spills
  past — the cushion on the fixed road, counted in the same device blocks.
  Audio standing here is late besides the output cushion, which is why the
  latency promise is only honest when both rows are read: at ×2 of 64 each
  stands at most 128 frames, and 2 × 2.67 ms is the worst the dial admits to.
  A backlog that reaches 100% and passes it spills its overflow, and the
  master meter's tooltip counts what went as `spilled`.
- **solver** is what a hosted plugin's solver costs, asked by name from two
  hidden parameters (Nice Dist's Face model publishes them): Newton steps per
  tick, smoothed, and the worst tick lately. A card that carries no solver
  answers nothing, and the field is left off the line.

Every field sits in a column reserved for the longest content it can ever
wear, so the numbers move and the words beside them stand still; a field whose
real words outgrow the sample widens only its own column, once.

Hover the readout for its meaning. Compare readings with editor windows open,
closed and minimized to help locate unwanted GUI activity. Rack need not dispatch
or instrument a third-party editor's rendering to see CPU work on the same thread.
No extra wakeups are introduced. The app remains safe Rust; the native query
lives in the existing project-owned `rack-window-input` boundary. It uses the
thread CPU clock on 64-bit macOS/Linux and `GetThreadTimes` on Windows. An
unavailable clock displays a dash. Only an existing Windows binding feature is
enabled; no new crate or dependency version is needed.

### Follow-up: high UI CPU before audio configuration

Observed on macOS while testing the UI-load prototype: UI CPU was high before
the audio transport was configured, then dropped after configuration. It has
not yet been checked whether stopping audio after startup reproduces the rise.
The cause is unconfirmed; this is recorded for later investigation, not fixed.

When revisiting:

1. Compare a warmed-up rack with audio running and stopped, using the same
   plugin roster and editor visibility. Also compare an empty rack.
2. Separate initial GUI/shader/plugin setup costs from sustained audio-off work.
3. Capture `FROST_PROFILE` and a native main-thread profile in both states.
   Check `Runtime::tick`, inactive-plugin parameter flushes/main-thread callbacks
   and editor servicing. These are candidate paths, not established causes.

### Shutdown and UI-thread boundaries

Both normal DSP shutdown and audio-off plugin retirement are cooperative. The UI
requests a stop and continues servicing the session, then joins only after the
worker reports completion. Audio-off retirement keeps configuration changes busy
until its worker finishes; close cannot destroy that session prematurely.

If a runtime is unexpectedly dropped before its worker finishes, its session,
editor parents, streams and worker handles enter a queue owned by the same UI
thread. Later runtime ticks service that queue and destroy completed native
instances on their owning thread. Drivers are released on a cleanup thread.
There is no unconditional DSP join in Runtime::drop. If the UI thread exits
with unfinished retirements, those resources are intentionally retained for
process lifetime: a host cannot safely kill foreign code, unload it while it is
executing, or move main-thread-only instances to a cleanup thread. This fallback
is for forced teardown, not a replacement for close-and-poll. A future embedded
rack must arrange continued retirement polling in its host event loop.

Windows editor visibility repair now makes one scan per UI tick, for up to
500 ms; it no longer sleeps on the UI thread while another GUI thread creates
its child. The existing editor frame-pump thread is otherwise unchanged.

Remaining boundaries from the threading audit:

- Plugin loading/initialization, activation/deactivation, state serialization,
  callbacks and native editor creation/destruction still call foreign code on
  its required main thread. A hung plugin inside such a call needs process
  isolation; moving the call to an arbitrary Rust thread is not a valid fix.
- Device opening and stream release already use workers. The DSP path remains
  serial, and graph changes occur after cooperative block-boundary shutdown.
- Linux/XWayland editor-loop startup and frame creation are pending requests,
  polled once per UI tick with ten-second deadlines. Native plugin attachment
  still runs on the main thread after the hidden frame is ready. Removing a
  card or closing the rack cancels pending frames; a cancelled or late startup
  reply shuts down its loop. Cancelled frame cleanup is ordered after creation
  and before a replacement request, so it cannot close a replacement editor.
  Synchronous startup/open helpers remain only in explicit integration tests.
  Xlib notification and native API calls themselves can still enter system code;
  asynchronous replies remove host-side channel waits, not that boundary.
- Offline host probe/render helpers synchronously service and wait for their
  workers. The live rack does not invoke these helpers for audio processing.

No new unsafe operations or dependency changes are required by the shutdown
queue. Windows visibility repair uses the existing project-owned Win32 boundary.

## Inspiration and non-affiliation

These are independent frost projects, not products sponsored, approved or
endorsed by the manufacturers or authors of referenced equipment. Third-party
names identify sources and inspiration only; trademarks belong to their
respective owners. An "inspired by" description does not claim an exact circuit,
measured sonic match, or trademark clearance. See the shared
[inspiration and reference notes](../docs/plugin-inspiration.md).
