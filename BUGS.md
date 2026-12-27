# Errata

Things measured, not assumed. Each entry: symptom, cause, evidence,
what we do about it. Read before debugging anything in this area.

## KWin 6.7.x — title-bar buttons silently dropped on relayout

**Symptom.** The rightmost decoration button (the close box) is absent
after the button set changes — e.g. a client pins `min==max` size
hints (KWin removes maximize, keeps close), then frees the hints
(maximize returns, close does not). A fresh window that never visits
the fixed state is unaffected. Any window redraw — resize, shade,
`qdbus6 org.kde.KWin /KWin reconfigure` — brings the buttons back.

**Cause.** KWin decoration repaint bug, not client state. Upstream:
[kde#521605](https://bugs.kde.org/show_bug.cgi?id=521605) (close
invisible until shaded/resized) and
[kde#522611](https://bugs.kde.org/show_bug.cgi?id=522611) (*rightmost*
button fails to draw; whichever it is, it disappears).

**Evidence.** `examples/minwin`, key R: native → fixed rung → native.
Hint round trip observed on the wire (winit source, `set_resizable`
wayland path = min==max; release = floor/ceiling cleared); frost's
policy emits nothing about buttons and no Wayland protocol message
exists to set a button set. Same transition, one button lost, inside
the compositor.

**What we do.** Nothing in code — the client's vocabulary cannot
re-request a button. If a band-aid is ever wanted: nudge the size by
one pixel once after freeing the hints (documented redraw trigger).

## winit 0.30 Wayland — configure dedup swallows wishes

**Symptom.** A resize completes visually but the app never receives
the final `Resized` event; engine state (surface size) can lag the
window behind.

**Cause.** winit drops any configure whose size equals the size it
last *wished for* (`new_size != self.inner_size()` gate,
`wayland/window/state.rs`). During an animated KWin resize the
intermediate configures arrive; the final one matches the wish and is
discarded. Also: a request issued inside a `Resized` handler stamps
surface geometry *without* sending a resize request — it can stamp a
fiction. Never request from inside the resize event.

**What we do.** `src/backend/app.rs` compares the window's reported
size against the surface's belief every frame and reconfigures the
surface on disagreement (A/B: free). Aspect correction is deferred
out of the event (`snap_aspect`).

## Reconfiguring a surface while its texture is still in hand

**Symptom.** `nice-tuner-standalone --release` dies with

```
thread 'unnamed' panicked at 'wgpu error: Validation Error
Caused by:
    In Surface::configure
        The `SurfaceOutput` returned by `get_current_texture` must be
        dropped before re-configuring via `configure` or retrieving a
        new texture via `get_current_texture`.
```

and the same words arrive from any host of `frost::embedded`, because
the frame that panics is the engine's. In a plugin there is no second
frame to learn from: the panic unwinds the host's editor thread.

**Cause.** `get_current_texture` answers `Suboptimal` by handing back a
texture *and* asking for a reconfigure in one breath — the chain is
stale, usually because the window's extent moved under it. `render`
took both halves at face value: it kept the texture in `output` and
called `resize()`, whose `surface.configure` reconfigures the very
chain the live output belongs to. Neither host installs an
uncaptured-error handler, and wgpu 30's default is
`fn default_error_handler(err) -> !` — `panic!("wgpu error: {err}")`,
which is where the exact shape of the words above comes from. Nothing
about the frame is wrong; the order of two drops is.

**Evidence.** Reproduced 2026-11-02 on this box. The suboptimal answer
is a driver's opinion and cannot be commanded, so it was summoned
rather than waited for: with `Success` answered as `Suboptimal` once,
on the first frame, the release binary aborted with exactly the text
above, `Frost::reconfigure_surface` under `Frost::render` under
`Embedded::new`. With the texture dropped before the configure, the
same forced answer survives, and the frame drawn is byte-identical to
the frame a plain `Success` draws — same SHA-256 as the known-good
capture — so the repair costs neither the frame nor a visible beat.
Why a given machine answered `Suboptimal` at all is not knowable from
the message: an extent change is the usual reason, and the first frame
after a configure is a known place to meet it.

**What we do.** `render` puts the texture down before asking the chain
to change, reconfigures, and acquires another from the chain that now
matches the window. The rule now holds at both places a frame
reconfigures: `apply_vsync_change` already ran after the `present` that
consumes the output, so its texture was gone by the time it asked.
Nothing tests the arm, because the answer comes from a driver: a
standing test needs a seam to answer `Suboptimal` on demand, which the
engine does not have — the evidence above came from hand-patching the
`Success` arm, and whoever builds that seam should leave the patch's
memory here.

## Measuring on this workstation

**Symptom.** Benchmark numbers from the agent sandbox are absurd and
inconsistent with any real run.

**Cause.** No `/dev/dri` in the sandbox: every adapter is llvmpipe
software rendering. All GPU numbers produced there are fiction.
Real numbers come only from `cargo run --release --example
benchsuite` in the user's terminal (`benchsuite.baseline` is such a
number).

## The float/sRGB frame-buffer test measures the driver's store

**Symptom.** There, `cargo test` fails
`float_and_srgb_frame_buffers_agree_where_the_window_can_tell`: the
stacked washes differ by 3/255 (deterministically, every run) and
1,792 pixels outside the wash differ by one step, where the
calibrated box passes both inside zero and one step. The panic
first names the wash bound; fix that one and the outside bound
fails too, so measure both before arguing about either.

**Cause.** Not the engine. The test stacks twenty 5% washes into an
8-bit sRGB attachment, so every blend step re-encodes linear→sRGB
and rounds, and the precision of that store conversion is the
implementation's own — the spec fixes the curve, not its rounding.
Both bounds are measurements of the calibrated GPU's fixed-function
unit. llvmpipe converts on the CPU: one code off the reference
curve on a single store, three codes accumulated across the
twenty.

**Evidence.** The sandbox, without `/dev/dri`: wgpu answers
`llvmpipe (LLVM 23.1.1, 256 bits)`. Worst inside the wash 3/255 at
(4, 36); outside, the worst is 1/255 — the 1,792 base pixels where
a lone opaque store rounds one code away from the test's own
encode — and every blended region lands identical. The 411
sibling tests pass.

**What we do.** The test asks `adapter.get_info()` which adapter
answered and holds two bounds per kind: a GPU must agree bit for
bit outside the wash and within one step inside; a CPU rasterizer
gets one step outside (measured) and four inside (measured three,
plus margin). The over-range clamp and the "the wash still
exercises rounding" pins stay exact for every adapter. Timing on
llvmpipe remains fiction as above — this whitelists precision,
not speed.

**The probe behind the numbers.**
`backend/tests/srgb_envelope.rs` (ignored; run it by hand like the
rest of the probes) measures the adapter's whole 8-bit sRGB
envelope. On llvmpipe it reports: the sampler-fetch→store round
trip is exact for all 256 codes — the driver's decode and encode
tables are one another's inverse, which is the contract the engine
actually lives on; the unpack table sits up to 0.0012 linear off
the ideal (0.34 of a local code step); the pack curve deviates up
to a rounding-tie distance of 0.125 of a step, which is where its
one-step-per-255 disagreements with the ideal curve, and with the
test's f32 reference, come from. Read those numbers as this
driver's signature: the probe asserts round-trip exactness,
two-step monotone breaks, and exact endpoints — properties no
implementation error excuses — and prints curve distances rather
than pinning them, because the spec bounds the curve's shape, not
whose rounding a driver picks. A future CI that pins exact bytes
is pinning one driver's opinion except at the endpoints.

## winit power preference

`RequestAdapterOptions::default()` is `LowPower`. On this box that
means the Raphael iGPU, with the discrete card idle, while the 4K
display hangs off the iGPU. Correct for the current display setup;
revisit if a monitor moves to the discrete card.

## NVIDIA's sRGB store, one step shy

Measured from the field — a Windows 11 GeForce over D3D12, July 2026,
a player's own test run: outside the stacked washes, where every
pixel is a single store and the two frame buffers were sworn
identical, the 8-bit sRGB attachment landed **one code** off the
test's f32 reference encode. The wash stack in the same run stayed
within the GPU's one step. The A/B test's table carries the family by
PCI vendor (0x10DE): a step allowed outside the washes, two inside —
the observed step plus the step a per-store disagreement can borrow
from accumulation. These are the *observed* numbers, not the
envelope: `backend/tests/srgb_envelope.rs` (ignored) has never run on
NVIDIA hardware, and whoever has one plugged in should run it and
replace this row with a signature the way llvmpipe's section carries
its measurements. What stays exact for NVIDIA as for every adapter:
the over-range clamp and the assertion that the wash still exercises
rounding at all.

## `tasklist` answers nothing to a token that may not read the process list

**Symptom.** Every running app looks departed at once. `Teller::announce`
lists an empty folder on a machine full of running apps, and `prune`
— the pass that heals the folder by deleting what the departed left —
deletes the cards *and the tellings of living strangers*. Surfaced as
one red test, `tell::tests::a_guest_reads_the_folder_and_the_telling`,
on a Windows box under a sandbox that will not let a child process
read the process list.

**Cause.** `src/tell.rs` asks `tasklist` the way the unix side asks
`/bin/kill -0`, and the two exit statuses mean different things:
`/bin/kill`'s *is* the answer (1 = no such process), while
`tasklist`'s says only whether it managed to answer at all. The arm
read a refused question's empty stdout as *gone*, and granted the
benefit of the doubt only to a spawn that failed outright.

**Evidence.** Measured on this box, Windows 11 over D3D12, 2026-10-28:

| asked of `tasklist /FI "PID eq …" /FO CSV /NH` | stdout | exit |
|---|---|---|
| a living pid | `"powershell.exe","44816","Console","1","67 608 K"` | 0 |
| a dead pid in range | `INFO: No tasks are running which match…` | 0 |
| a pid past what the filter parses | nothing (`ERROR: Invalid query`) | 1 |
| any pid under a denied token | nothing (`ERROR: Access denied`) | 1 |

The third row costs the tests as much as the engine: `4294967290` was
the ghost pid in both telling tests, chosen as *a pid that cannot be
ours*. Under a correct `alive` it reads **refused**, which is not an
answer of *gone*, so the number cannot be the tests' control any
more. They manufacture a departed pid instead — a child spawned, seen
living, waited for, and released, the last handle dropped because the
handle is what keeps a dead process in the list — and ask the control
question of the same probe the folder asks. A box that cannot answer
gets no verdict out of that probe either: the two tests that turn on a
departure fail there and name the probe as the suspect, rather than
passing on a question nobody was able to ask.

**What we do.** `alive` reads existence from the pid's own CSV field
and whether there is an answer at all from the exit status; refused or
absent, it declines to guess. On a box where the probe cannot answer
the folder lists every card and deletes none, which is what it
promises — but the tests do not report that state as health. A box
that knows it is silent says so once, where it is configured, and
`FROST_TELL_PROBE_UNAVAILABLE=1 cargo test` then checks the claim that
does survive a refused question: nothing deleted, nobody hidden.
Proven on this box in both directions — plainly, the refusal surfaces
as two failures naming it; under the declaration, the folder's actual
behaviour, the stale card standing and still listed, is exactly what
the tests assert.

## nice-tuner — opening the settings page silences live ASIO audio

**Symptom.** On Windows with the ASIO backend and a driver that has both
directions (measured with the Komplete Audio ASIO Driver, running with
`--test_freq 220` so the answer does not depend on anything being plugged in).
Audio is fine after launch. The moment the settings page opens, the tone stops
and the waveform is gone — before any dropdown is touched, before APPLY. It
never comes back for any input channel; quitting and restarting restores it.
Nothing is reported anywhere: APPLY does not fail, the status line stays empty,
and the settings file is written correctly, which is why the same configuration
works on the next cold start.

Reported first as "input channel 2 shows no waveform after APPLY", because the
page has to be open to change the channel: the teardown happened on opening the
page and the channel change was merely the next thing noticed.

**Cause.** A capability query shuts down the driver the running stream is
using. ASIO permits one loaded driver per process, and `asio-sys` 0.4.0 guards
a second load with a handle stored on the `Asio` *value* that loaded it
(`bindings/mod.rs:445-458`) — so `Asio::new().load_driver(name)`, which is what
a query does, finds an empty guard and is granted. The temporary `Driver` then
goes out of scope at the end of the query, and `Drop for DriverInner`
(`:1035`) runs `stop`, `dispose_buffers`, `ASIOExit` and `remove_current_driver`
(`:1017`, `:987-997`) against the driver the stream is still holding. The stream
is never told; its callbacks simply stop.

The query path in `nice-tuner/src/devices.rs` opened its own `Asio` for every
capability question, and opening the settings page asks several. The
`DriverAlreadyExists` error the documentation expected to see here was never
reachable across handles, so nothing refused and nothing reported.

**Evidence.** `--test_freq` substitutes its tone inside the audio callback, so
its disappearance means the callback stopped rather than the meter misreading a
channel; it stops exactly on page open, on both input channels, and survives
neither wait nor repeat. Reading of the two sources above, and the fact that a
restart — which reloads the driver from scratch — is the only thing that cures
it. The earlier suspicion that cpal's duplex buffer hand-off on reconfigure was
involved is retired: no reconfigure is needed to reproduce this, and a
channel-only change does not restart the streams at all
(`tuner_ui::audio_dirty` has no `input_channel`).

**What we do.** The audio path claims the driver before cpal loads anything and
holds the claim in the value that owns the streams, after them, so it is
released only once both are gone; capability queries then answer unknown rather
than load (`devices::asio_stream_live`, `devices::asio_caps_answered`, pinned
by the test `a_capability_query_is_refused_while_a_stream_owns_the_driver`). The
settings page loses nothing, because its ASIO answers already come from a child
process that loads drivers in a process of its own.

**Confirmed.** 2026-11-06, on this machine: with `--test_freq 220` the tone now
survives opening the settings page. The mute that remained on *picking a
channel* was a second defect, and it is the entry below.

## nice-tuner — picking an input channel mutes the tuner and APPLY cannot undo it

**Symptom.** Measured once the page-open teardown above was fixed, so nothing
but the pick itself was in play. With the tuner running on channel 1, choosing
**channel 2** in the settings dropdown mutes it *immediately, before APPLY*.
APPLY does not bring the sound back. BACK returns to the tuner with the pitch
still being decoded and no monitoring at all. Re-opening settings and selecting
channel 1 restores the sound at once, on the pick, without APPLY.

**Cause.** Two decisions that agreed with each other and were both wrong. The
dropdown wrote `shared.input_channel` the moment a row was picked — its comment
read "Channel select is live for both meter and detection. No restart" — while
`standalone::audio` opens the stream with exactly as many input planes as the
*applied* setting names. A pick above the applied width therefore aims the
selected-plane index in `standalone::process` (`Processor::run`) past the end of
the buffer; `.get()` yields nothing, and neither the meter nor the monitor is
fed, while the plugin still analyses the channels it actually has — which is
precisely why the display decoded a pitch with no sound. That the draft was
already in the audio state also made APPLY pointless: `audio_dirty()` did not
list `input_channel`, so APPLY filed the change as a parameter and reopened
nothing.

**Evidence.** Reproduced by observation in both directions, three times, with
`--test_freq 220` so the audible tone is the instrument: mute on pick, no
recovery on APPLY, recovery on picking the width the stream actually has. The
reading of `audio_dirty` and `Processor::run` explains all three behaviours
without further instrumentation.

**What we do.** A draft is a draft: the dropdown, the defaults button and the
snapshot's channel reconciliation touch `settings` only. The live atomic is
written from applied state — by `standalone::audio` when it opens a stream, and
by `leave_settings` when a draft is discarded. And `input_channel` is now in
`audio_dirty()`, so APPLY rebuilds the stream at the width the channel names.
Pinned by `a_wider_channel_is_an_audio_change_not_a_live_parameter`; the two
older channel tests asserted the draft wrote live state and now assert that it
does not.

**Confirmed.** 2026-11-06, same machine, `--test_freq 220`: picking a wider
channel leaves the tone alone, APPLY drops it for the moment the stream takes to
reopen and it returns on the new width. That pause is the change itself — a
channel is a property of the stream, so asking for a different one means a new
stream, and no wording in the panel can make that instantaneous.

**Consequence worth knowing.** Asking for a wider channel means asking cpal for
more input planes, and the stream layer accepts one or two, so channels beyond 2
now fail at APPLY with the unsupported-configuration message instead of opening
a stream the meter cannot read. That is the ASIO port limit
(`docs/asio-host-review.md`) surfacing as an error rather than as silence, which
is the smaller wrong.

## nice-rack — a deliberate click did nothing, and a held red outlived the click

**Symptom.** Photographed from a plain series rack (`Gate → Eq → Echo → Tuner →
Dist → NAM`, every card an ordinary stage): a clip cleared at the Eq's output
meter left reds standing elsewhere in the rack, and clicking around — including
at stubs that were *not* red — changed nothing at all. No error anywhere; the
reds simply held.

**Cause.** Two laws, found the hard way, one of them innocent of this particular
photograph. The guard that bit was this: *"a click on a meter that is not red
acknowledges nothing"* — so an operator clicking the rack around looking for the
red clicked nine cleared stubs nine silent no-ops, and the held reds stayed. The
other suspect was the acknowledgement walk itself, which followed lanes; that
law was wrong too — blind to cards dropped above or below a wire and to lane
rejoins — but a plain series chain walks the same under both laws, so the walk
was not what this rack had seen. Fixing the walk first and the guard after is
why the photograph took three clicks to explain.

**Evidence.** The rack's shape was known — one chain, no branches — which made
the two walks provably identical and cleared the walk of *this* symptom; the
guard reproduced the symptom on any chain. The walk's law is now columns, not
lanes, pinned by `a_clip_reports_itself_and_everything_the_signal_reaches_after`
and `a_card_dropped_onto_a_wire_is_downstream_of_everything_it_carries`, and its
dedup by `no_meter_is_answered_for_twice`; held reds by
`a_collapsed_meter_still_reports_the_clip_it_remembered`.

**What we do.** The click is the read: a deliberate click acknowledges from
wherever it lands, red or not, then clears where that clip's signal went — its
chain onwards, onto the trunk where its lane ends, into every lane leaving the
trunk (`acknowledged`, `RackUi::acknowledge_clip`). The only thing that keeps a
meter red against a click is a clip still live, which re-latches the same beat.
The operator-facing form is the meter law in `nice-rack/README.md`. Recorded
2026-12-27 from the Dec-8 morning note; the photographs are gone, the triage is
kept.

## nice-rack — a near-full green bar with honest audio meters under it

**Symptom.** In the timing ledger's stack row under the Eq, a bar read nearly
full green while the audio meters beneath it — reading the same moment — said
nothing was near full. Waiting did not fade it. Photographed.

**Cause.** The paint ledger had become a museum. One editor's expensive
first-open paint sample had frozen into its card when a poke stalled, and the
stack walk carried that frozen value — a whole phantom frame — on every bar
downstream of the stalled editor, forever: an average nobody was feeding and
nobody could retire.

**Evidence.** The bar's value was not a measurement of now at all: it matched
the Gate editor's first paint, not anything the running audio was doing; and the
silent frames of a *known* panel had been timed and entered as cost rather than
as absence, which fed the museum on every idle beat.

**What we do.** Every paint sample carries its instant, and the bars read the
mean *aged to now* — a half-life of silence (`PAINT_REST_HALF_LIFE`, 0.5 s)
retires whatever the feed stops feeding, pinned by
`a_rest_from_pokes_fades_the_mean_instead_of_lying`; a known panel's silence is
measured as silence, not as cost. Recorded 2026-12-27 from the Dec-8 morning
note.

## nice-rack — an editor window opened white and stayed white

**Symptom.** The `Nice Gate — live` editor window opened onto its white
background and never painted, for any click, wait, or repeat. Quitting the rack
of course cured it; the window had simply died on arrival.

**Cause.** The beat mark is a window property: the rack stamps the editor's
child so its paint pump stands down and the rack's pokes do the drawing. The
belief was one-way — stamped once at attach, trusted forever — but child
windows churn: a plugin or a rebuild recreates the handle under the mark, and
the rack went on pacing the dead one. The live window, never stamped, never got
a poke: painted white forever, painting for nobody.

**Evidence.** Commit `5873e05`; the law is spelled where both ends live — "the
mark is a fact about a window, never a promise"
(`nice-plugin/src/window.rs`, `nice-rack/src/frames.rs`), with the rack
re-stamping its churned children inside the poke path
(`nice-rack/src/editors.rs`, `the_beat_follows_the_plan_and_sweeps_the_strays`),
and the panel re-reading the mark from the *current* child every draw, resuming
its own clock the moment the mark is gone.

**What we do.** Both ends self-heal: a recreation costs one missed frame, not a
dead window. Recorded 2026-12-27 from the Dec-8 morning note; the third of its
three photographed symptoms, and the last unique fact it carried.

