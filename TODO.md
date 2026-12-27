# TODO

A parking lot for engine possibilities that are worth having but not yet
scheduled. Each item states what it is, why it matters, and what standing
work already covers — or fails to cover — it.

## Headless GUI test harness (offscreen render + golden images)

**The possibility.** Run a `Process` — a game, an example, a widget
scenario — with no window at all: adapter → device → render into an
offscreen target → read back → PNG. Feed input as data (pointer
positions, button edges, virtual `dt`), capture frames, and diff them
against committed golden images in CI. The GUI gets tested where it
actually lives: the render path, not just the state machine.

**Why it matters.**

- GPU rendering is currently the one untested layer. UI behavior is well
  pinned by input-level tests (`Ui::begin_input`, `menu_frame` — 7 tests
  for the menu bar alone exercise open/toggle/track/dismiss frame by
  frame, no rendering), but nothing asserts that a frame *looks* right:
  layout drift, an off-by-one marker, a widget painted at the wrong `z`
  all pass today.
- Golden images need reproducibility, and software rendering provides it:
  the same llvmpipe code runs bit-identically on every CI machine and
  every run, while hardware drivers vary by vendor and version. Goldens
  pin *changes* (a refactor that moves a pixel fails loudly); an
  occasional cross-check of one golden on real hardware closes the loop
  with the GPU's slightly different rounding.
- CI needs no GPU: a plain container plus the software Vulkan driver is
  enough. (Verified on the dev box: `vulkan-swrast`'s lavapipe gives
  wgpu a presentable `llvmpipe` Vulkan adapter where the Mesa *GL*
  fallback cannot even create a window surface without `/dev/dri`.)

**What already stands.**

- `Config::render_size` (fixed virtual resolution): an offscreen buffer
  of exactly the given physical pixels at scale 1.0 — the determinism
  contract golden tests want, and a blit path already in the engine.
- `Ui::begin_input` and `menu_frame`: the input-driven half of the UI is
  already a pure state machine, testable with synthesized frames and no
  window; the harness extends the same idea upward, not from scratch.
- Immediate-mode discipline everywhere (declare-every-frame) means a
  captured frame plus the input history fully describes the scenario.

**What to build.**

1. A headless run path: adapter→device without `create_surface` today
   `run_configured` panics at `no compatible surface format` without a
   presentation-capable surface; a `run_headless(process, size, n_frames)`
   (or `Config::headless`) skips the window and renders to the offscreen
   target only.
2. A virtual clock: the harness scripts `dt` per frame instead of the
   wall clock, so animations replay identically forever.
3. Frame readback: `copy_texture_to_buffer` → `Frame` → PNG writer.
4. A golden-image test tool: committed PNGs + tolerance (RMS/lsb-aware)
   diff — never bit-exact promises; float rasterizers drift a lsb even
   under llvmpipe.
5. CI recipe: any container + `mesa-vulkan-drivers` (Ubuntu/Debian
   lavapipe); `VK_ICD_FILENAMES` if the loader needs pointing.

**Lessons from the field** (why the obvious shortcuts fail):

- Screen-poking with synthetic X11 input (XTEST/xdotool) is the weakest
  driver of GUI tests: KDE's Remote Control gate silently blocks it,
  window placement varies, and the compositor gets a vote. Drive the
  app's own input path instead — deterministic and desktop-free.
- The Mesa **GL** backend (llvmpipe via EGL) cannot present window
  surfaces without a DRM render node — it configures as off-screen only
  (`wgpu` then correctly reports no surface formats). The **Vulkan**
  software driver (lavapipe) does not have that limitation, so headless
  paths should prefer Vulkan, and offscreen mode sidesteps WSI entirely.

## Content-gated glow plumbing (emissive plate, bloom chain, HDR frames)

**The possibility.** Make the scene's second color output, the bloom
chain's always-on plumbing, and the float frame itself answer to the
*content* of the frame rather than the capability of the adapter: a
frame in which nothing declared emission and no surface asked for glow
draws with the single-output scene entry point, and the emissive target
is never cleared nor written. The app-level sibling: `hdr_frames`
becomes an opt-out word, and an app that never asks for light above
white renders an unorm8 scene target — half the scene write, half the
present read, no tone fold.

**Why it matters.**

- Measured in the field: walking the baseline on 2026-10-19 caught the
  610M floor halved (2136.9 → ~1002 fps, stamped into
  `benchsuite.baseline`) by the era that landed the float buffer (§7),
  the plate (§8) and the tone-mapped present — about 0.56 ms/frame of
  fixed cost, and the fill floor is the one line with nothing else to
  hide it in. The bandwidth arithmetic says shared-memory iGPUs pay
  most, exactly as §7 and §8 guessed ("a lower-end GPU pays for
  attachments *and* passes"); the M4 Max got away with +0.6 %.
- The bench floor is the theater case, but every menu page, letterbox
  plate and glow-off frame pays the same, and a non-HDR app pays it
  whole. The plate's own comment admits the principle: a target nobody
  writes is a second full-res allocation spent for a look that never
  arrived.
- §8's caveat named this gap outright: *"Skipping the chain when
  nothing emitted would need either a readback or a CPU-side hint
  about what the scene contains, and neither is built."* The CPU-side
  hint is nearly free here, because emission and glow are declared per
  node per frame — the frame builder knows before it encodes anything.

**What already stands.**

- All four scene shaders already carry both entry points — `fs_main`
  returns the color, `fs_emissive` the `SceneOut` pair — so standing
  the plate down needs no new WGSL, only a pipeline variant keyed on
  the frame's emission fact.
- `Bloom::dormant`, the blit's per-level `if (u.bloom_a.x != 0.0)`
  guards and the `u.tone > 0.0` fold already stand down at run time;
  what never stands down is the scene pass itself.
- The gamma substitution and the linear-surface fallback already teach
  the present two shapes of world, so a float-versus-unorm frame
  format is not new plumbing.

**What to build.**

1. One per-frame fact from the draw list (any emission non-zero, any
   glow asked), one pipeline key bit, and the plate's clear skipped on
   frames that need no plate.
2. A policy choice first: per-frame gating (a toggling game gets dark
   frames cheap) versus an app-level opt-out (simpler, covers bench,
   menus and every non-HDR app; misses a game that toggles). Start
   with the opt-out word and let the flag decide later.
3. The honest price, §7/§8 style — interleaved pair of one binary,
   same window — *on the 610M*, the 2-CU iGPU of the campaign box
   (benchsuite.baseline was walked there; §14 is its re-walk): every
   existing measurement of this cost was taken on machines with fill
   to spare, and the whole reason to build the gate is that the
   scarce machine sees more.

## The lighting loop's next multipliers

**The possibility.** Three levers beyond the reach reject, each with a
suite line to price it against:

- **A light prepass.** `light_mix` evaluates per pipeline, per covered
  pixel, per overdraw layer. A compute pass evaluating the field once
  per pixel into a float buffer the scene pipelines add would make the
  cost scale with pixels covered, not pixels times overdraw — paid for
  with one full-res read and write per frame, so it wins only with
  many lights and a deep scene. `lamps-40` is the line that prices it.
- **A strided occluder walk.** `occluded()` chases a block's records
  through their bounds — a dependent-load chain; a fixed-stride
  parallel array breaks the chase. The packer's reach disk already
  made the chains short, so this lever is smaller than it looks;
  re-measure against `occluders-100` before building it.
- **Per-light tile visibility.** Lights breathe in intensity, not in
  position; with static occluders a per-tile visibility answer could
  persist across frames and resolve most pixels' blocks from cache.
  The suite's static-vs-drifting pair exists to show exactly this
  difference.

**Why it matters.** The hill reached its 60 on the reach reject; these
are the levers for the *next* ask — more lamps, soft taps where
`taps-9` still stands as the cliff, or a bigger world — and they are
listed now while the measurements that price them are fresh and the
era's fixed cost is attributed and out of the way.

**What already stands.** The reject and the reach disk (`5dc7ba1`)
reduced the per-pixel cost to *lights that reach* × *occluders that
are near*; every lever here compounds on that shape, and the walked
baseline is the meter.

## The web port's mosaic: detail decimated between the scene and the page

`docs/benchmarking.md` §16 carries the measurements; this is the open end of them. The web
build compiles, makes its device, clears the loading card and draws a frame whose **detail is
decimated**: a rectangle asked for 256×128 arrives the correct height, twice the width, half
covered, as a square wave of 8 pixels on and 8 off at period 16, with its pixel count
preserved. Flat opaque output through the same pipeline is correct on both platforms, which is
why the breakage reads as "text is torn" rather than "the frame is wrong".

The old entry here blamed the light field's float bit-pun. It is dead, and worth keeping as a
note about method: the theory died because `examples/placement.rs` draws *unlit* rectangles and
shreds them, and because `5d69399` — the last commit before the emissive target existed — shreds
identically in a real browser. Suspects that nothing has questioned are rumours.

- **What is settled, by measurement.** Canvas size (CSS, buffer and style agree, dpr 1); CPU
  geometry (`user_to_pixels` is diagonal with a centred translation; the desktop probe lands
  user (-300,-200) at pixel (211,583) and the browser's *rows* are exact); uploads (texel for
  texel); the blit's filter; bloom and the float frame buffer (`hdr_frames = false` changes not
  one pixel); and the fragment coordinate's source — `@builtin(position)` replaced by a vertex
  computed varying, hardcoded geometry, a hard step for `smoothstep`, an exact viewport quad for
  the oversized triangle, all producing **byte-identical** frames.
- **Where the fault is, and where it is not.** Firefox 157 — rust-wgpu, the very library this engine
  builds on — draws the probe **correctly** on this same machine, GPU and driver; it needs
  `dom.webgpu.enabled` and `gfx.webgpu.ignore-blocklist` in `about:config` on this distro. `wgpu`
  native here is clean as well, which is what §14 is measured on, and no Chromium switch moves the
  frame by a pixel — not the shader disk cache, not GL compositing, not partial raster. **Dawn is the
  fault**, and the reproducer is `examples/placement.rs` with `web/place/index.html`: two boxes, a
  word, ninety lines, nothing else from the engine.
- **The hole to start from.** Four fragment-stage edits produced byte-identical frames, which is
  either proof that the fragment stage is not what reaches the page or proof that three of those four
  builds never carried the edit — only the coordinate probe's string was checked against the shipped
  wasm. Check the artifact's bytes before believing any null result in §16, then hunt the construct
  Dawn mishandles: a flat opaque colour comes through untouched while anything position-dependent is
  decimated at a period of 16, and that difference is the shortest road to a reduced repro.
- **The port has never run here.** §1 to §14 of the benchmarking document are Apple M4 Max; §15
  and §16 are today. `git bisect` from `592e8a1 web dev` (11 October, where the page first
  exists) to here finds no commit that judges clean, so there is no regression to find and no
  earlier good frame to read a fix against.
- **The instruments, so the next hour starts here.** `examples/placement.rs` draws two boxes and
  a word in colours nothing else uses, so a bounding box is a measurement and not an impression
  (`--dump` prints what was asked for). `tools/web-render-judge.sh` builds `minwin` for the
  browser, photographs it headless and scores the 16-pixel signature — 0.41 on the desktop
  frame, 2.10 on the broken one, line at 1.0 — and is built to be run under `git bisect run`.
  `web/min/` and `web/place/` are the pages that serve them; their `pkg/` is generated.
- **Cheap insurance, unrelated to the mosaic now.** The bit-pun is still load-bearing in three
  places (light mask, receiver mask, and the `lit` flag riding an `f32`) and is documented at
  the WGSL end but not at the Rust end, where a reader only sees floats. Whatever else happens
  to the port, *"this integer must survive a float's bit pattern"* belongs above the struct that
  does it — the lesson of this entry is that an undocumented pun is a suspect that never gets
  cleared.

## The host-role test driver (frost plays the guest)

**The possibility.** A test that behaves like a stranger's application rather than like a game:
it asks for the device and the surface itself, constructs the embeddable engine through the
public API, feeds input as data, calls `frame()` on a rhythm of its own choosing, and asserts
what the engine did with all of it. Not a mock of a DAW — a mock of *any* host, which is the
only kind of host this repo can test against, and the only one whose bad behaviour has to be
survivable.

**Why it matters.**

- The embedded path is where frost stops owning the process. It landed with
  three unit tests (`src/backend/tests/embed.rs`) that measure the adapter and
  lay out the pipeline's bind group — enough to catch a wrong limits claim, not
  enough to catch a wrong frame. nice-tuner is a workspace member now and its
  tests run in the gate, but none of them drives a frame: what is still missing
  is a host in this repository that calls `frame()` and reads the consequences,
  which is the thing a plugin cannot contribute because the plugin is the
  stranger being tested against.
- The churn will come from this side. A change that breaks only the guest — a setter that stops
  clearing held keys, resize settling that honours every call instead of the quiet tenth of a
  second, a present mode that starts waiting — fails nothing here today, and surfaces as a
  frozen GUI in someone else's process.
- Being in `tests/` rather than `src/backend/tests/` is the substance, not the location: an
  integration test cannot reach `pub(crate)`, so a green run proves an outsider can drive the
  engine, which is what `pub` promises and what a unit test could quietly fail to establish.
- Panics are the case no other test can make. In a host a panic is the host's crash, and the
  fork's `Embedded::new` *asserts* on the host's device limits — a third party's configuration
  mistake, detected correctly and then reported by unwinding through their event loop. The
  driver's first assertion is that a device requested with downlevel limits yields `Err`, not a
  panic.

**What already stands.**

- `tests/monster_means.rs` and `tests/monster_sprites.rs`: driving the engine from outside the
  crate is already a shape this repo uses, so this extends a pattern rather than opening a
  directory.
- The input state is the seam the port extracts anyway: the `WindowEvent` arms become the
  setters both drivers share, so a fake host feeds the same code the winit loop feeds instead of
  a copy of it that can drift.
- Item 1 of this file is the enabling half of the stronger assertions. *The same scene through
  the guest path produces the same bytes as through the offscreen meter* needs exactly the
  readback machinery the headless harness wants and `docs/benchmarking.md` §38's ceiling check
  wants — one buildable thing, three debts paid.
- `winit` is already a dependency, so the driver can open a window nobody sees and hand its
  surface to the engine as a dev-dependency, costing consumers nothing.

**What to build.**

- A `FakeHost` in `tests/host_role.rs`: instance, adapter, device requested via
  `frost::embedded::device_limits`, a hidden window for the surface, and a clock the test owns,
  with `resize`, `key`, `pointer`, `scroll`, `focus`, `occluded`, `frame`, `advance(Duration)`.
- The assertions that need no pixel, which is most of the contract: `dt` measured rather than
  assumed (drive at 7 ms, then at 90 ms, and check what the `Process` was told); a resize
  settling after the motion stops rather than once per call; losing focus clearing held keys and
  buttons; a zero-sized surface and a lost surface reporting the documented `FrameError`s; an
  exit request standing until the host clears it.
- The pixel assertions behind item 1 and behind the per-chip fingerprint guard (`b33fc3c`),
  because a byte-exact claim is conditioned on the GPU exactly as a frame rate is.
- The constructor failures, each an `Err` carrying a sentence a host can act on and each
  reachable only from outside the crate: downlevel limits, an adapter from a different
  `Instance`, a surface format whose sRGB twin the hardware does not offer.
- **Deliberately not here.** baseview and nice-plug specifics, editor-open latency, a DAW moving
  the panel to another display: those belong in nice-tuner's gate, where the DAW is. The line
  worth holding is one sentence — frost tests that the contract holds when a stranger drives it,
  nice-tuner tests that one particular stranger keeps its end — and the contract itself goes in
  `docs/embedding.md` when the port lands, so both suites cite one text instead of each keeping
  its own guess.

## nice-tuner: migrate native CoreAudio queries to a safe wrapper

The app currently uses our project-owned `nice-tuner/crates/core-audio-device`
wrapper, which isolates the native calls and exposes a safe, read-only API.
Its [safety review](nice-tuner/crates/core-audio-device/SAFETY.md) documents the
contracts and checks. The following remains a future upstream migration:

- [ ] Replace `nice-tuner/src/devices/core_audio.rs` with public safe APIs from
  the `coreaudio` crate once upstream has addressed the safety issues identified
  in the [review of version 0.6.2](nice-tuner/docs/coreaudio-review.md).
  Re-review the fixed release and its regression tests before adopting it;
  do not patch or vendor the dependency locally.

  The review identified:
  - Safe construction of custom property descriptors allows a caller to label
    numeric data as a CFString. `get_custom` trusts that label and can interpret
    the returned number as an invalid pointer. The misuse compiled without
    unsafe code; it was deliberately not executed.
  - Several range/format decoders and encoders use typed pointer reads/writes
    on `Vec<u8>` storage without guaranteeing the required alignment. This is
    a source-level safety defect; no resulting crash was demonstrated.
  - `BufferFrameSizeRange::valid_sizes()` can overflow while doubling a `u32`:
    an artificial boundary case reproduced a debug panic and can loop after
    wrapping with release overflow checks disabled. Its power-of-two buffer
    list and the sample-rate helper's range minima also need care when
    presenting device options.

  Preserve queried input/output channel defaults, current buffer sizes and
  `None` for unsupported properties. Validate the replacement with read-only
  queries on real devices, including missing/disconnected devices. This
  migration replaces our local CoreAudio wrapper only. The standalone
  audio-buffer setup is isolated in `nice-tuner/crates/plugin-buffer`, and
  optional Windows placement in `nice-tuner/crates/window-position`;
  nice-tuner itself denies unsafe code in every feature configuration.

## What joining the workspace left open

Three things the member move deliberately did not finish, each with the shape of
its verification written down so the next person does not mistake it for a detail.

- **`docs/embedding.md`, now that the port has landed.** The paragraph above
  asks for one text both suites cite: what a host owns and what frost owns, the
  two rules (never block the caller's thread, never panic at a bad frame), what
  `surface_lost()` means and what ends it, which units each setter takes and
  why the cursor's differ from winit's, and that `dt` is measured. Today that
  contract exists in module documentation spread over `backend/embed.rs` and in
  a commit message, which is where a contract goes when nobody has to agree to
  it. The `FakeHost` above should be written against this file.
- **The font licence is in the bundle; the archive is somebody else's hands.**
  `nice-tuner/src/gui.rs` embeds `assets/fonts/FiraCode-VariableFont_wght.ttf`,
  which is OFL: embedding is permitted on condition that the licence text travels
  with the font. Closed on the build side — `cargo xtask bundle` writes
  `assets/fonts/OFL.txt` into the VST3 bundle at `Contents/Resources/OFL.txt` and
  lays a copy at `target/bundled/OFL.txt`, and `nice-tuner/scripts/check.sh` fails
  if either is missing or is not the tree's own copy byte for byte. What stays open
  cannot be closed here: a CLAP is deliberately one file, so its text reaches a user
  only if whoever packs the installer takes it along, and no check in this repository
  can see into the artefact someone eventually zips.
- **The plugin now inherits `-C target-feature=+crt-static`.** That flag is in
  `.cargo/config.toml` at the workspace root for the engine's reason — a game
  that ships as one file with no VC redist — and it applies to every target in
  the workspace, including a VST3 that loads into somebody else's process, where
  a second static CRT and heap is generally the wrong shape. `check.ps1` and
  `check.sh` clear `RUSTFLAGS` for the plugin's own build, and the bundle in this
  session was built that way; neither fact has been measured in a host. Load
  `target/bundled/Nice Tuner.vst3` in a DAW both ways and then decide which is
  right, rather than keeping whichever was inherited.
- **Quote one path upstream and a build-time setup disappears.** History, kept
  because the upstream bug is unfixed and this workspace no longer builds the
  crate it stops: `azo` replaced cpal's ASIO host, and the `windows` job of
  `.github/workflows/gate.yml` fails a build whose graph contains `asio-sys`.
  The report itself still belongs in RustAudio/cpal, which is where the crate
  lives. `asio-sys`
  0.4.0 — a member of the cpal workspace, so the report belongs in
  RustAudio/cpal — downloads the ASIO SDK when it cannot find one:
  `Command::new("powershell").arg("-Command").arg(format!("Invoke-WebRequest
  -Uri {URL} -OutFile {}", path.display()))` at `build.rs:303-311`. The path is
  interpolated **unquoted**, so when `%TEMP%` lives under a user name containing
  a space — the majority of Windows machines, including the one measured here —
  PowerShell splits the argument, answers `PositionalParameterNotFound`, and
  asio-sys turns that into `panic!("Failed to download ASIO SDK")` with nothing
  about the space in it. Measured twice on one machine, same folder, two
  spellings: `C:\Users\Per Lindgren\…` fails, `C:\Users\PERLIN~1\…` downloads
  8,910,208 bytes, unpacks 48 files with `asio.h`, and builds in 32.9 s. The fix
  is `{}` → `"{}"`. It is worth a pull request rather than a local workaround
  because the failure looks like a missing SDK, and the person it stops is likely
  to go and configure a path they never needed — which is how
  `.cargo/config.toml` grew a `CPAL_ASIO_DIR` default that quietly disabled the
  fallback for everyone and had to be deleted.

## nice-tuner: own the ASIO host side of the stream

**Where this stands.** Half of it is built, in a different shape. The owner is
`nice-common/src/asio_io.rs` over `azo`, whose `azo-sys` declares the COM
interfaces in Rust — so there is no SDK, no build script of ours, and no
`frost-asio` crate to write; cpal's ASIO host is out of the Windows graph, so
nothing else holds the driver, and the enumeration this section's "already
stands" paragraph describes lives in `nice-common/src/devices.rs` now. One
`createBuffers` carries input and output in one call, and each channel's format
is read from that channel instead of inferred from channel 0.

What is **not** done is the port naming this section opens with: the buffers
still go to the driver's first *n* channels, because `Wanted` carries counts and
`asio_io.rs` maps `0..wanted.inputs` over them. The experiment below (mutating
`channel_num` on a carried cpal stream) no longer applies — the stream is ours,
and the open question is now smaller and harder to answer from a desk: what a
real driver makes of a buffer list that names input 3 and no other. That needs a
multi-input interface and someone feeding input 3.

**The possibility.** nice-tuner opens its ASIO stream itself — one
`ASIOCreateBuffers` carrying input and output together, each buffer bound to the
port the user named — instead of asking cpal for *n* channels and accepting
whichever ports that happens to mean. The shape to design against: a guitar
through a preamp on input 3, tuned with the stream holding that one input port
and no other. The ASIO SDK's own sample host is the reference.

**Why it matters.**

- It is the difference between a tuner that can follow a signal and one that
  cannot. On a six-input driver under ASIO today, inputs 3 to 6 are unreachable:
  cpal's ASIO host binds buffers to `channel_num: 0..n` and nothing in
  `asio-sys` 0.4.0 lets a caller say otherwise, so the panel's channel list runs
  to six while the stream layer accepts one or two.
- It removes a class of restart-shaped bugs rather than one instance. With one
  owner, no other code path can be holding a driver handle whose `Drop` shuts
  the running stream down — the defect now recorded in `BUGS.md`, found while
  chasing the channel-2 silence, and guarded today only by a flag the rest of
  the process has to remember to respect.
- It puts the SDK under our own build script: one place that quotes its paths,
  verifies the headers it needs, and says one sentence when they are absent.

**What already stands.** The settings panel no longer asks cpal anything on the
ASIO path — names come from the registry, and channels, rate and buffer sizes from
one `asio_caps` load per driver per pass, answered by a child process whenever a
stream owns the driver (`nice-tuner/src/devices.rs`). The
output device, buffer and rate rows follow the input under ASIO, because one driver
owns them. The review that maps the terrain, including a public-API experiment that
might deliver most of the feature with no new code at all, is
`nice-tuner/docs/asio-host-review.md`; the upstream quoting fix for the SDK download
is the bullet immediately above.

**What to build.** First the experiment, because it is cheap and it decides the
rest: mutate `channel_num` on a carried `AsioStream` and see whether a real driver
delivers on the port named, which needs a multi-input interface and someone able to
feed input 3. If it holds, depend on nothing new and expose real port selection. If
it does not, the crate: `frost-asio` beside the four existing `nice-tuner/crates`
members, carrying SDK discovery and compilation, driver load, the duplex buffer
setup, the sample-type conversions for whatever format the driver reports, and a
`SAFETY.md` like its neighbours — with cpal's ASIO host compiled out so exactly one
thing owns the driver, and `devices.rs` no longer mapping `"asio"` onto a cpal
`HostId`. In parallel, the small upstream ask: an explicit-port variant of
`prepare_input_stream` and `prepare_output_stream`, so the durable version of this
is a public API rather than our own FFI.

## The exact azo pin means nothing will report a newer one

**What is pinned.** `nice-common/Cargo.toml` asks for `azo = "=0.6.1"`, exact, as
the workspace already does for `ron`, `clack-host` and `nam_engine`. That is not
version hygiene: this repository argues from azo's source *by line number*.
Twenty-six places across eleven files spell out a path into `azo-0.6.1`'s source —
twelve of them in `nice-common/src/asio_io.rs`, five in `nice-common/src/devices.rs`,
seven in `nice-azo`, where the ASIO vtable is declared by hand on the strength of what
`azo-sys` 0.4.1's trait says about the slot order — and `nice-tuner/README.md` records
the azo and azo-sys versions those readings were made at. A caret would let
`cargo update` move all of that underneath the citations, leaving them pointing past
the code they describe.

**Why it needs a check-back.** Exactness is the right failure mode for a build and
the wrong one for awareness. `cargo update` now refuses to move azo, so no lockfile
diff will ever surface a newer one — and upstream is not dormant. 0.0.1 to 0.6.1 in
under four months (2026-07-22 to 2026-11-12), 22 releases, two of them breaking
inside a single month, and 0.6.0 published and then yanked on the same evening that
brought 0.6.1.

**What to do when one lands.** The manifest carries the short version of this, in
the comment above the requirement.

1. Re-read the citations rather than trusting a changelog: `grep -rn 'azo-0\.6\.1'`
   over `*.rs` and `*.md` lists every place that names a file and a line, and every
   one of them has to be opened in the new source.
2. Bump the requirement and re-run the two legs that can see the ABI —
   `cargo test -p nice-azo --test abi`, then `cargo build -p nice-azo` followed by
   `cargo test -p nice-azo --test in_process -- --ignored`, which loads the built
   DLL and walks its vtable the way a host does.
3. Re-record the versions in `nice-tuner/README.md`, which notes beside the MIT
   licences what was read at which version.
4. Read what azo-sys declares while there. Its `FutureSelector` already names the
   ASIO 2.3 system-preference selectors — `SET_IO_FORMAT`, `GET_IO_FORMAT`,
   `CAN_DO_IO_FORMAT` — and the `IoFormat` struct, none of which `nice-azo`'s
   `future` module declares: a host asking `canDoIoFormat` is answered by that
   module's catch-all rather than by a named refusal. Its optional `undocumented`
   feature carries the transport, input-gain and output-meter selectors, which is
   what a host would use to meter the rack's output. Neither settles the open
   question in `nice-azo/src/sys.rs` — whether ASIO 2.3 adds vtable *slots*, which
   only a host built against 2.3 can answer — but a bump is the moment to notice if
   `azo-sys`'s trait grows one.

## What ships is declared by its own crate, and two things that do not fit that

**What changed.** `tools/release/build.py` used to keep a list of ten package names,
which was a copy of `bundler.toml`'s sections with nothing checking the two agreed, and a
hard-coded `count != 28` beside it. Each shipping member now says so itself, in
`[package.metadata.nice]`: `ship = true` and `binaries = N`, nine plugins saying three (a
CLAP, the library inside the VST3 bundle, the standalone executable) and the rack saying
one. `build.py` reads that out of `cargo metadata`, refuses a member that ships without a
positive count, builds what it found, and checks the archive against both the sum and each
member's name appearing in a path. A member that says nothing is not built for release,
which is the right default for a signed download.

**Still hand-written, and it can drift.** `.github/workflows/release-licenses.yml` names
the same ten packages again, for `cargo xtask release-notices`, in a spelling `build.py`
never uses: `nice-rack-standalone` rather than `nice-rack`, because the alias that turns
one into the other belongs to `nice-tuner/xtask/src/release.rs` alone. Deriving that list
too means either repeating the alias in YAML or giving xtask a way to print the names it
would ship under. Until then, a new shipping member gets its dependency notices into the
archive through `package-release` without the PR-time check ever resolving them, so that
check cannot claim the archive's notices are the ones it examined.

**And `nice-azo` fits neither shape.** `package-release` requires every named package to
have a binary target and bundles every one of them except `nice-rack-standalone` through
`bundler.toml`, so naming `nice-azo` there makes xtask look for a `Nice Azo` bundle, and
its `bundle_name` fails outright when that section is missing. What it ships is a bare
`niceazo.dll` and `nice-azo-ctl.exe` with a registration step: a third kind of content, in
xtask, before it can carry `ship = true` and a `binaries` count. Two things come free with
that work - the archive's walk already audits every PE by magic bytes, so the DLL gets the
`VCRUNTIME140` and `msvcp140` refusal it needs as a DLL OBS loads for a whole session - and
one thing has to happen first: `createBuffers` has to move audio, which is milestone 1 in
`nice-azo/README.md`.

## GUI themes (one palette, many skins)

**The possibility.** Every colour the GUI draws comes from one named palette that
a process hands to its widgets, instead of each widget carrying its own numbers.
Then "a theme" is a value — a table of colour roles — and a second skin, a light
skin, an accessible one, or one borrowed from the host's own chrome, is a second
table rather than an edit spread across every panel in the workspace.

**Why it matters.**

- Right now a theme means finding numbers. `rgb(` appears 144 times across the
  workspace's Rust files, 47 of them in `nice-rack/src/gui.rs`; the helper behind
  those numbers is copy-pasted eleven times — `nice-common/src/ui.rs:1164`,
  `nice-common/src/dropdown/selector.rs:256`, `nice-common/src/knob.rs:24`,
  `nice-rack/src/gui.rs:100`, one in each of the six plugin panels, and a plain
  `fn rgb` at `nice-nam/src/ui.rs:148` where even the `const` was dropped.
- The names already disagree with themselves. Four places inside nice-common keep
  a private colour table, and they use the same words for different colours:
  `GREEN` is `rgb(103, 237, 175)` at `nice-common/src/ui.rs:1174` and `0x4ade80`
  at `nice-common/src/dropdown/selector.rs:247`; `DIM` is `170, 164, 183` in the
  first and `107, 114, 128` at `nice-common/src/meter.rs:272`; `MENU_BG` is
  `45, 39, 59` in `ui.rs:1178`, a near-black `0x0d0a16` in the selector, and a
  third shade again in `nice-common/src/tooltip.rs:26`. Nothing breaks today
  because nothing compares them; a theme pass has to compare them.
- The meter gate showed the cost of the alternative. Making a stub box brighten in
  the colour its own bar would have used meant first introducing `LEVEL` in the
  rack (`nice-rack/src/gui.rs:115`) so the bar, the two master meters and the stub
  could not drift apart. That works for one colour and one crate; it is not a
  theme, and the next such colour will be argued again.

**The census landed (December 2026).** The roles exist: `nice_common::style` is a
`Palette` of nineteen fields, the dark skin is one const value of it, and the
nineteen names are published as consts bound to that skin so today's call sites
— which live in `const` contexts — compile unchanged while the seam stays open.
`knob`'s seven names (`nice-common/src/knob.rs`) forward through it, and the
sweep went crate by crate: nice-common's four private tables resolved to the
majority value (the settings page's popup ground moved to the near-black every
real dropdown already used; the dropdown's and tuner's second-generation green,
amber and off-white retired to the house pair), the tuner's whole hex palette
became role bindings, nice-nam's eighteen unnamed literals got names and lost
their runtime `rgb`, and the rack rebound every one of its sixty — dropping two
of its three ambers into one voice on the way. The twelve numbers the census
first left as one crate's own art were then each asked one question — *would
this change under a light skin?* — and eleven answered yes: a paused plate, a
dragged card, a plot's floor and hairlines, a wire one lift for the pointer,
even the grey of an absent undo arrow. They are roles now too (`CARD_PAUSED`,
`CARD_DRAG`, `PLOT`, `PLOT_HOVER`, `GRID`, `WIRE_HOVER`, `TICK_CLIP`,
`PEAK_HOLD`, `TRIM_LINE`, `CLIP_TRACK_HOVER`, `DELETE_INK`, `EMPTY`), each
still drawn by exactly one crate but skinned with every other colour — a
single-crate owner was never a reason to opt out of the theme. Eleven
copy-pasted helpers are one: the echo keeps its `rgb` for the magic-eye tube's
face, the workspace's single colour that declines every skin because it
pictures a physical thing, commented so where it lives. The table tests what
words cannot: the inks rank down to absence, the surfaces climb, the states sit
where they must (a hovered wire lifts toward `LIVE` but never out-shines it, a
dragged plate flies above every resting one and below the face the pointer
answers to, the trim line out-shines every ink on its track), the signals are
three glances
apart, and the one deliberate tie (`BORE` and `CARD` pitch as one number in the
dark skin) is pinned so the skin that separates them must say so in the diff.
`LEVEL` stays as the rack's name for the level slot, now spelled
`nice_common::style::GREEN`; the colour a stub brightens to and the bar it
stands for cannot drift, which was the point of naming it. The immediate-mode
discipline does the rest of the work: a skin is data read once per frame, so
nothing cached has to be invalidated when the table changes.

**What to build.** A theme is now a second value of `Palette` — but a live one,
not a second const: the settings panel that already hosts the rack preferences
picks it, `Settings<P>` persists it, and the drawing code reads the chosen value
where it today reads the consts (the consts' definition site is the one seam the
census deliberately left standing). The test writes itself once two skins exist:
build two themes whose roles are all distinct numbers and assert that a widget
asked for the role it used, which no amount of per-file `rgb` can be made to
answer. An accessible skin and a host-chrome skin are then tables, not sweeps.
Nothing here needs a dependency — a palette is a struct of `Color`, and `Color`
is already one of ours.

## Panel plumbing the plugins still copy (the survey after the meter feed)

**The possibility.** A December 2026 survey compared `nice-echo` against the six sibling
panels (wah, phase, dist, pi-face, eq, nam) file by file to find what should exist once.
The largest finding — the meter plumbing, five shared-state fields, the publish block at
the end of every `process()`, and the live/dB/tick block in every `ui.rs`, seven copies
of the same ~45 lines — has since landed as `nice_common::meter::feed` (`MeterCells`,
its `publish`/`tick`/`live`, the 250 ms window) plus `timing::now_ms` replacing the eight
private `now_ms` copies. What follows is the rest of that survey, kept with its evidence
so the next pass starts from measurements rather than from a fresh read of seven panels.

**Why it matters, and what the meter round proved.** The pure-move route works and is
cheap when the copies are byte-identical: one extraction, per-crate deletion of
`meter_updated`/`METER_LIVE_MS`/`now_ms`, and the existing net — `block_stats` unit
tests, each crate's `tests/no_alloc.rs` running the real `process()`, and the standalone
pump tests asserting `input_peak` and `buffer_frames` — caught nothing because nothing
changed. The move also bought coverage the duplicated code never had: the live/dB
conversion is now unit-tested in nice-common, where before it was only reachable by
running a plugin's audio thread. The feature-gating answer generalised too: plugins
enable nice-common's `widgets` in hosted and standalone builds alike, so `widgets` now
carries `crossbeam` alongside `frost` and a shared home exists for anything an audio
thread and a panel touch.

**Candidate 1 — the settings page (to nice-common's `ui` feature, beside `AudioPanel`).**
Six copies of one ~40-line `draw_settings_page` (open/keep the shared panel, note the
last message, feed `live_frames` and window geometry, `panel.process(...)` behind the
control-channel door, close on `Back | Applied`) and one identical `process()` preamble
(`control::take_error()` → reset `applied`/`panel` → STANDALONE_MODE+settings-page
dispatch with `chords.clear()` → params guard): pi-face `src/ui.rs:762` + `899`,
phase `683` + `~931`, wah `647` + `729`, eq `1143` + `~1208`, dist `513` + `~600`,
echo `1896` + `2366`. Five copies are byte-identical except comments; echo diverges only
in carrying `status: Option<String>` where the others keep `message: String` — a
deliberate evolution documented at echo `ui.rs:918-932`, and the superset the wrapper
should adopt (its hosted/standalone caption logic stays in echo). The wrapper wants the
plugin's two inputs as parameters: `available: bool` and a `fn(Settings<P>) -> …`
request builder; every other input it touches (`buffer_frames`, `logical_size()`,
`window_pos`) is an identical field on every `*SharedState`. nice-common's `ui.rs`
already unit-tests the panel this wrapper drives (the apply-preservation and
failed-apply tests around its `App`); the wrapper itself deserves one test in the same
style. **Leave the tuner's page alone** — its device-apply flow is intentionally richer.

**Candidate 2 — the row strip (to nice-common's `widgets`, beside `knob`).** The
tape-style control strip — a `Row { label, readout, x, y, half, fill, positions, active,
hit }` built from the `Dial::ALL`/`Switch::ALL` slot tables (fill from
`range().normalize(value)`, one lit segment per switch position), sorted top-down and
left-right, drawn label-left/readout-right over a BORE bar — exists twice, ~120 lines
each, byte-identical including comments and sort tie-breaks: echo `ui.rs:704` + `1382` +
`3176` and pi-face `ui.rs:405` + `708` + `1160`. Echo's builder adds a drum/knob branch
*around* an otherwise identical body (its filter is `is_drum()`/`visible(drum)`; pi-face
needs none), and echo caches geometry by mutating `row.fill` in place (`1489-1548`)
where pi-face rebuilds each frame — the extraction takes rows by iterator and leaves
caching, like the filter, the plugin's business. This is the best-tested UI code on
either side, under the same test names in both panels (`every_control_has_a_caption_a_tip_and_a_place`,
`no_two_controls_share_a_slot`, `the_view_reaches_every_parameter_the_host_sees`,
`the_layout_stays_inside_the_window_at_every_size` — echo ~`4392-4561`, pi-face
~`1361-1452`); none of them touches pixels, so the extracted `draw` wants one smoke test.

**Candidate 3 — the window plumbing (to nice-plugin, not nice-common).** The seven
`impl nice_plugin::WindowState for *SharedState` blocks are byte-identical modulo the
type name for wah/dist/eq (`src/editor.rs:27-63` in each) and near-identical elsewhere,
above an identical field set (`logical_size`, `scale_factor`, `open`, `window_pos`,
`pending_geom`, `buffer_frames`, `dropped`) and two identical 3-line accessors; the
`main.rs` files are identical except the crate name (40 lines × 7); `standalone/control.rs`
is 25 lines × 6 identical except doc sentences; and each crate's test-only
`standalone/process.rs` opens with byte-identical `activate`/`pump_once` harness helpers.
The cheap shape is delegation — a core struct with default method bodies, or small
declarative macros for `main.rs` and the control endpoints — with `save_geometry` staying
a plugin hook (it calls each crate's `Settings::save_window`) and echo's compact
pre-creation sizing staying in echo. One deliberate trap: the `STANDALONE_MODE` static
exists in all eight plugin crates (echo, wah, phase, dist, pi-face, eq, nam, tuner).
Per-crate is *probably* redundant — each hosted dylib statically links its own copy of
nice-plugin — but "probably" is not a link-topology answer: collapsing it must be
verified per binary, or the macro-parameterises the static and nothing else moves.
Guards are thin here (echo's `editor.rs:111-130` hosted-resize test is the only one),
which is the argument for delegation over the struct-with-overrides rewrite.

**Cheap items, worth one small pass.** `format_hz` is identical in wah
(`ui.rs:158`), phase (`184`) and eq (`394`), under identical tests named
`hz_speaks_like_a_player` (wah `1391`, phase `1742`) — move it with its test.
`step_position` is identical in echo (`ui.rs:1372`) and eq (`1074`); pi-face's
`next_position` (`699`) is the +1-only variant, worth folding only if it agrees.
`clip`/`clip_port`/`point_in` exist three times inside and beside nice-common
(`ui.rs:1223-1263`, `dropdown/selector.rs:307-330`, `nice-tuner/src/tuner_ui.rs:1195-1223`)
— an internal dedup, trivial. Echo's test-only `estimate_text_width` (`ui.rs:2020`,
"FiraCode is 0.6 em") belongs beside the `fonts` module so the other panels' layout
tests stop assuming the constant privately. The palette and `rgb` consolidation is
already owned by the **GUI themes** section above — its census (`rgb(` 144 times, four
conflicting private tables inside nice-common) is the one to cite there, not repeat.

**Deliberately not to extract** (the survey's honesty list, so the next pass does not
re-litigate it): the `apply_history`/`cancel_drag`/`record` skeleton (~50 lines × 6)
shares control flow but the per-`Step` match arms are each plugin's vocabulary and the
status-saving rules genuinely diverge — fifteen shared lines do not pay for a behaviour
change, and the fold/commit semantics already live once in `nice_common::history`. The
per-crate `impl Command for Step` looks derivable until you notice *which kinds fold*
differs on purpose (echo folds rotary switches, pi-face and eq fold only continuous
controls). Pointer bookkeeping (hover/grab/armed/release, ~25-40 lines × 6) is
near-identical at the edges but typed to each panel's own `Hover`/`Hit` enums; a rewrite
to share fifteen lines is the wrong trade, at best a future macro. The undo-corner
placement differs by design and the widget beneath it (`history::buttons::Pair`) is
already shared. And nice-echo's picture-preset stack (`capture_picture`/`apply_picture`)
has exactly one copy: define the trait when the second plugin asks for it, not now.

**The pumps hand out whatever block landed, and that stays.** Both drains —
the rack's DSP owner (`runtime.rs`, `io.input.slots().min(BLOCK)`) and
nice-plugin's standalone `pump_once` (`slots().min(max_frames)`) — call the
graph once per wake with everything that accumulated, so a late wake arrives
as one 128-frame call instead of two of 64. It is legal (CLAP declares
1..=max and this family's plugins were taught by a panic to size from
`frames_count`), it never drops, and the *average* call stays exactly the
configured period. Chunking the drain to a fixed beat was considered when
the tuner's page printed the variance, and declined: nothing in the house
needs a steady block today. If an oversampler or a latency promise ever
does, chunk both pumps in the same pass that unites them — they are two
copies of one loop.

## A switch for the card, beside the switch for the cable

**The possibility.** Give every card the control its cable just got: one click
that takes the plugin out of the path and puts the dry signal back where the wet
was, remembered in the rack file beside the trims and the breaks. The engine has
been able to do this since the beginning; the rack has never had a handle on it.

**Why it matters.**

- The capability is built and unreachable. `ProcessorSlot::bypassed`
  (`nice-rack-engine/src/audio.rs:60-61`, whose own doc comment says *Fixed for
  this plan*) makes a node add its dry copy through a `Delay` the length of the
  plugin's latency (`:523-527`, `:676-678`) instead of running the plugin, so a
  silent card stays in time with its neighbours rather than arriving early. Every
  construction site in the workspace passes `false`
  (`nice-clap-host/src/graph.rs:339`, `nice-clap-host/src/graph/live.rs:308` and
  `:408`); the only `true` anywhere is a test helper
  (`nice-rack-engine/tests/audio_graph.rs:44`). The word does not occur in
  `nice-rack/src` at all.
- A broken cable already stands in for it, and poorly. Now that a right click
  opens a wire, the way to hear a card out is to break the cable feeding it —
  which is right for chasing a fault and wrong for asking whether the change came
  from the cab or the amp, because the break silences everything downstream too
  (`:661-668` makes it feed silence to the dry copy deliberately). Two questions
  want two switches.
- Latency is the part that cannot be wished away later. The bypass `Delay` is
  sized at plan build from the flag, so a card planned as live owns a zero-length
  delay line and its `bypass.add` path degenerates to a plain add (`:117-124`).
  Flipping a plain `bool` at runtime would therefore drop that card's latency out
  of the graph and move every other card relative to it — the exact thing the
  plan-time sizing was there to prevent. The fix is not subtle but it is not
  free: plan every card with `bypass_latency` equal to its own latency whether it
  is bypassed or not, and let a live flag choose which path runs. That spends
  `channels × latency_samples` from the one `SAMPLE_BUDGET` (`:88`, `:109-114`)
  that the per-edge arrival delays already draw on, so a rack of long-latency
  plugins gains a second reason to answer `BufferBudgetExceeded` at load.

**What already stands.** Three things this feature needed and found waiting. The
per-key `AtomicBool` in `WireLevels` is the shape a live bypass wants — a cell
addressed by wire key, read in the audio thread, written from the GUI, held
across a rebuild by identity rather than by position. The three writes a break
takes are already lined up in one place (`RackUi::set_open_circuit`: the meter's
`open_circuit`, the runtime's remembered set, the engine's slot), and a card
switch wants the same triple with the id keyed to the card instead of the wire.
`SavedPlugin` shows how a bool joins the file without a migration:
`#[serde(default)]` on `open_in`/`open_out` (`nice-rack/src/lib.rs:86-89`). And
the engine already refuses a bypass it cannot honour,
`PrepareError::BypassRequiresMatchingChannels` (`:520-522`) — the check a live
switch has to keep enforcing when a plugin swaps its channel count under it.

**What to build.** Decide the latency answer first, in the engine, and let it be
visible: build the bypass delay at the card's latency always, and change
`bypassed` into something the audio thread can read — an `AtomicBool` on the
slot is the whole mechanism. Then one place to turn it, and that is a real
question rather than a second flag: the corner box is the only handle a card has,
and a left click there already means something else. Then a read for a card out
of circuit, and one `bool` in `SavedPlugin`. The test that matters is the one the
current code makes impossible: plan a two-card rack, bypass the first while it is
running, and assert that the second card's output has not moved in time — a claim
no plan-time flag can be made to answer. Nothing here needs a dependency, and
nothing needs a plugin's cooperation: no plugin in the tree reports its own
bypass, so the host's dry copy is the only bypass there is.
