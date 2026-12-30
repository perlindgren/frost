# nice-azo

A virtual Azo device: the rack's stereo output, presented to the machine as a device any ASIO
host can select — OBS records it, a DAW prints it, no cable involved.

Three nouns, and the difference between them is not pedantry:

| Noun | What it names | Where it lives |
| --- | --- | --- |
| ASIO | the interface — Steinberg's, declared here rather than licensed | the 24 vtable slots, `bufferSwitch`, `createBuffers`, `HKLM\SOFTWARE\ASIO` |
| `azo`, `azo-sys` | the Rust crates that implement a *host* for that interface, which is what `nice-common`'s asio transport is built on | `=0.6.1` and 0.4.1 in `nice-common/Cargo.toml` |
| Azo, `nice-azo` | this device | "Nice Azo", `niceazo.dll`, `Local\NiceAzo.Bus.1`, `nice-azo-ctl` |

So: **Azo speaks an ASIO-compatible interface and is not itself ASIO** — no SDK, no C++, no
licence. What is *not* implied by that is a different interface: a device documented as "not
ASIO" would be a device nobody can open, and this one is in a host's dropdown precisely because
it presents as an ASIO driver — same 24 slots, same `HKLM\SOFTWARE\ASIO` keys. "ASIO" is also not
a thing to be free of in the rack's settings: that field accepts any registered driver, which is
what makes this device useful.

The genuinely non-ASIO part is having several driver objects in one process, and that is this
repository's addition rather than ASIO's rule. `azo-sys` points at why the distinction exists:
there is no IID for the original `IASIO` at all, so each driver's interface is a private
redeclaration using the implementation's CLSID as its IID, which it calls "a horrible abuse of
the COM system" (`azo-sys-0.4.1/src/lib.rs:15-24`). One object per CLSID is therefore all the
COM layer ever promised; a host keeping them apart is the host's doing. `nice-common`'s transport
does keep them apart — an array of driver states "where one pointer used to be"
(`nice-common/src/asio_io.rs:61-62`), sized by `SLOTS = 2`, the live driver and the copy
(`nice-common/src/asio_io.rs:112-114`), with one callback set per slot because a driver's
callbacks carry no user data. A third device in one rack process is a bigger `SLOTS` and a third
callback row (`nice-common/src/asio_io.rs:729-730`), not a different interface.

Where this stands: the **feeding side works, on the machine it was written for** — the rack
running its own driver with `Nice Azo` as its second output, and a second process reading the
published blocks out of the shared page at the rate they were promised. `createBuffers` cuts the
half-buffers, the clock calls `bufferSwitch` on the instance's own thread, and what the host wrote
is published on the bus, with a per-block peak per channel stamped beside it so a second process can
tell silence from a guitar solo. The **reading side is built and measured, and has not yet been
believed by a third party**: a host that names inputs is served from the page — `tests/receive.rs`
and the DLL legs show a host at its own block size and rate hearing the tone that was published,
pitch and level and all — but no program that was not written here has opened the device and heard
something it wanted. That last sentence is the one milestone 2 is waiting on, and the driver's own
account of a host's request is what will show why it does not work when it does not. That account goes
out on two channels: `OutputDebugString`, which is the right one and, on the machine this was debugged
on, carries nothing — and a file the user names, which is the one that works. See
[the trace](#the-two-traces) below.

```mermaid
flowchart LR
  subgraph rack [nice-rack process]
    HW[ASIO driver, the real device] --- GRAPH[plugin graph] --- COP[asio_io::Copier]
  end
  subgraph azo [niceazo.dll, loaded into each host]
    direction LR
    OBJ[driver object + clock] --- BUSIF[bus handle]
  end
  subgraph other [OBS / DAW / any ASIO host]
    RD[reader instance + clock]
  end
  COP -- "bufferSwitch, its own clock" --> OBJ
  BUSIF == "shared section: one stereo pair" ==> RD
  RD -- "bufferSwitch" --> APP[the host's audio]
```

## What the shape had to be

An ASIO driver is an **in-process COM server**: `CoCreateInstance` builds it inside the
application that selected it (`azo-0.6.1/src/driver.rs:222`). Three consequences decided
everything else:

* **The DLL cannot own the hardware.** In the rack's process the real device is already held by
  the rack's first ASIO driver; ASIO loads one driver per process per device, and the second
  slot is exactly what `Wanted::second_device` was built for. So this device owns nothing but
  a page of shared memory.
* **The producer is the rack and it already exists.** `nice-common`'s transport copies the
  output block onto a second driver's channels at that driver's own clock, resampled by
  `Monitor`, and — decisively — *never opens a second driver's inputs at all*
  (`asio_io.rs:419-421`). So a driver instance learns its role from what its host asks for in
  `createBuffers`: outputs only means the rack is feeding, inputs only means somebody is
  reading. No protocol field is needed to say it, and no ASIO extension has to be invented.
* **A virtual device has no crystal, so every instance has a clock** (`win::clock`), and every
  clock is somebody else's neighbour. The gap is paid for by resampling — `Monitor` again, on
  the reading side — and disclosed by `getLatencies`, which reports block plus two blocks
  rather than a number that flatters the device.

## The wire

`src/bus.rs`: one `Local\`-named page-mapped section, 257 KiB, no pointers in it — indices and
atomics only, because a mapping lands at a different address in every process. A ring of
32 768 frames (683 ms at 48 kHz) with one monotonic write cursor; each reader keeps its own
cursor and may fall half a ring behind before it is pulled forward and counted. The writer
never waits: a dead observer costs itself a discontinuity, never the rack's audio. A 750 ms
lease on the producer's slot means a rack that was killed rather than closed cannot wedge the
device, while a rack that is merely *paused* keeps it.

Eight reader slots, each publishing its pid, its frames consumed, its slips, its silent frames and —
as the gap to the producer's newest frame, in `watch` — the delay that reader is living with. That
table is what lets `nice-azo-ctl watch` say which of your applications stopped keeping up; since
milestone 2 it has real rows in it, and two bugs about those rows came out of reading them from a
second process for the first time. A reader that arrives at a bus an hour old was being counted as
one that fell half a ring behind, and moved to *half a ring behind*, which it then stayed for the
rest of its life: 16 384 frames, 341 ms, against the 10.67 ms `getLatencies` answers. And a slot
handed on from a dead holder kept its counters, so `watch` charged a new application for a stranger's
silent frames — four runs of one cold block read 128, 192, 384 and 576. Both are `Reader::attach`'s,
both are tested in `tests/bus.rs` now, and the live leg in `tests/in_process.rs` measures the
difference: 0 to 128 frames of lag, `slips 0`. A slot is claimed by a *process*, so two instances in
one host share a row. It is also the reason the control panel is not in the DLL: a driver showing a
dialog needs a message loop in an apartment it does not own, so `controlPanel` starts
`nice-azo-panel.exe` - a Frost application of its own, in `crates/panel` - and answers `ASE_OK`
(`win::object::control_panel`).

## The interface

`src/sys.rs` declares the 24-slot vtable (`IUnknown`'s three plus ASIO's 21) by hand, in the
order two independent sources agree on: `azo-sys` 0.4.1's trait — which is the host this
repository already ships — and cwASIO, a clean-room MIT reimplementation whose driver skeleton
fills the same slots in the same order. No Steinberg SDK is needed or wanted: the tree's rule
about it (`.cargo/config.toml`, `BUGS.md`, the gate's own assertion) is the reason a driver has
the same reason a host had.

A hand-written declaration needs more than a comment beside it, so there are two tests and they
check different things. `tests/abi.rs` pins the sizes and the slot count. `tests/in_process.rs`
loads the built `niceazo.dll`, walks `DllGetClassObject` → `IClassFactory::CreateInstance` → the
vtable by slot, and reads the answers back across a module boundary: a name, a channel count, a
ladder, a latency, a `future`, the four half-buffer addresses `createBuffers` writes back, the
sample position after the DLL's own clock has been running, and the words a refused `createBuffers`
answers with. That one is the test that would notice a slot in the wrong place — a DAW calling
`getLatencies` and being handed a buffer ladder — and it has now noticed two real bugs: an
instance that had committed to `Prepared` before the buffers failed to exist, which is one `start`
away from a clock with nowhere to put a block (hence `Instance::plan` and `Instance::commit` being
two calls); and a clock whose wait loop could not observe its own timer, described under
*Verification* below. Both were invisible to every test above the clock.

| Question | Answer | Where |
| --- | --- | --- |
| Channels | 2 in, 2 out, group 0, `ASIOSTFloat32LSB` (19) | `config::CHANNELS_PER_SIDE`, `sys::SAMPLE_TYPE_F32_LSB` |
| Rates | 44 100, 48 000, 96 000; `canSampleRate` compares to within 0.01 Hz so a rate that round-tripped through an `f32` still opens | `config::RATES`, `driver::Instance::can_sample_rate` |
| Buffer sizes | min 32, max 256, preferred 64, granularity **1** | `config`, `driver::Instance::ladder` |
| Latency | output: block × 2 (the half-buffer and the block in flight). input: block × 4, because a reader's resampler will not start on less than `consume::CUSHION_BLOCKS` and a DAW that was not told places its recording early by exactly that | `config::latency_frames`, `driver::Instance::latencies` |
| `future` | `kAsioCanReportOverload` yes (it is counted), time code and input monitor no | `driver::Instance::future` |
| Control panel | starts `nice-azo-panel.exe` from beside the DLL and answers `ASE_OK`; `ASE_NotPresent` with a sentence when there is no panel beside the DLL or the launch was refused. Both OBS ASIO hosts press the button and discard the answer, so the answer is the window | `win::object::control_panel`, `crates/panel` |

Granularity 1 is the decision worth stating: a ladder of exactly 32/48/64/96/128/192/256 is
not expressible in ASIO, whose granularity is one number — either arithmetic or `min · 2ⁿ`.
The device therefore admits **every** size in 32…256, which is what it genuinely does (the bus
does not care about block size, and the copy into it is resampled anyway), and shows the seven
in its own UI. The cost is one number: hosts that insist on 512 or larger cannot open it, and
`config::MAX_FRAMES` is the only line that changes if that turns out to matter.

Registration is the two keys every host of consequence reads —
`HKLM\SOFTWARE\ASIO\Nice Azo` with `CLSID` and `Description`, and
`HKLM\SOFTWARE\Classes\CLSID\{…}\InprocServer32` with the path and `ThreadingModel=Apartment`
(`win::register`). The first pair is also what this repository's own host enumerates, so the
device appears in the rack's "second output" dropdown without any code on the rack's side.

`Description` is `"Nice Azo"`, exactly, because it is an identity rather than a caption: it is
what a host reports the driver by, what a settings file stores, and what `Wanted::second_device`
is compared to with `==` — a miss there is reported as "not registered" rather than guessed at
(`nice-common/src/devices.rs:523-537`). A longer value with the same prefix at its start is
listed in the dropdown and unusable by name; that was measured, and `tests/register.rs` now pins
the whole line rather than checking the text merely mentions the name.

## What is built, and what is not

Written, and covered by `cargo test -p nice-azo` (56 tests, and 12 more behind `--ignored`: all
twelve against the built DLL, and one more - `tests/self_probe.rs`, behind `--features self-probe` -
that needs the device registered):

* `sys` — the declaration. `tests/abi.rs` on the layouts, `tests/in_process.rs` on the calls.
* `driver` — the state machine: the ladder, the rates, the latencies, the roles, the `plan`
  and `commit` split, the refusal of a second `createBuffers`, the channel names, `future`.
  `tests/driver.rs`.
* `bus` — layout, lease, takeover, reader table, silence-not-repeat, and the `Bus` handle that
  carries a mapped address instead of borrowing it, which is what lets one instance keep the page
  in `State` and hand the region to its clock thread. `tests/bus.rs`.
* `settings` - the two numbers a person is allowed to choose, where they live
  (`HKCU\Software\Nice Azo`, so no elevation and no dependency on who installed the driver), what
  an unusable stored value turns into (the built-in number, plus a sentence naming the value and the
  range, never a refusal to open), and the rule that they are read when a host opens the device and
  never while one is running. `settings::tests`, and `what_a_user_chooses_is_what_the_next_host_is_offered`
  against the built DLL.
* `stream` - the feeding side's audio path: the half-buffers as two planes per channel, one tick
  (flip, `bufferSwitch`, publish, count), the deadline that defines an overload, and the two
  counters a host's thread is allowed to read mid-block. `tests/stream.rs` drives it with a fake
  host whose callbacks are the real `unsafe extern "system"` kind and reads the frames back
  through `bus::Reader` — that round trip is what the `Bus` handle exists to make expressible.
* `consume` — the reading side's parts: bus → in-process queue → `Monitor` → block.
  `tests/consume.rs` covers the two ends the tick cannot show from inside — a page with nobody
  feeding it, and the difference between a page that is not this device's bus and a bus with no
  producer yet — and `tests/receive.rs` is the same chain with a tone through it: a host's own
  block size and rate, the two halves alternating, what it hears measured for pitch and level,
  two hosts on two clocks off one bus, and a producer that appears while the host is already
  running.
* `win::clock` — `tests/clock.rs`: that a 2 ms period really fires about 100 times in 200 ms, and
  that dropping a clock ends the callbacks and waits for the one in flight.
* `win::debug` — the reader for the one log route a driver has, so that "the host could not open
  this device" can be answered with what the driver actually said. `tests/debug.rs` plays the
  writer's half by hand: a pid and a UTF-16 line in `DBWIN_BUFFER2`, an ANSI line in `DBWIN_BUFFER`,
  and the demand that each arrives once, with the pid that wrote it. What it cannot test is
  `kernel32`'s half of the protocol, which is said where it was tried.
* `win::register` — `tests/register.rs` on the text `install --print` hands a user to paste into
  an elevated prompt, including the exact `Description` line, and inline tests on the path that
  goes into `InprocServer32`: absolute, because a host's working directory is nobody's guess, and
  without the `\\?\` prefix `canonicalize` adds, because a `.reg` file has no syntax for it and a
  person reading the key has to be able to copy it.
* `tests/self_probe.rs` is the dogfood leg and the only one that needs the machine configured
  rather than just built: `nice-common`'s azo transport — the code the rack runs on — enumerating
  the drivers in `HKLM`, resolving `Nice Azo` by name, and reading the rate list, the ladder and
  the channel layouts out of the DLL it loaded from the registered path. It has found one bug
  already, described under *Verification*.
* `win::section` and `win::object`'s class factory, exports and guarded vtable: no unit test of
  their own, and `tests/in_process.rs` is now more than a walk of the slots — it cuts real buffers
  against the built DLL, starts the real clock, and asserts the blocks arrived in the shared page
  that every other process on the machine maps.

Not built, in the order the milestones below imply:

1. A third-party host. `tests/receive.rs` measures the reading side end to end — a producer
   publishing 64-frame blocks at 48 000 Hz, a host that asked for 128 frames at 44 100 Hz, both
   channels arriving at 1 000.0000 Hz against the 1 000 that went in, at 0.899995 and 0.399998
   against the 0.9 and 0.4 they were published at, 40 blocks, `starved` at zero — and
   `tests/in_process.rs` proves the same path exists across the DLL's own boundary. What neither
   can do is be Reaper. No ASIO host on this machine is scriptable from here, so "OBS records what
   the rack plays" is still a sentence in a milestone table and not a measurement.
2. Teardown and rate/size changes under a live host, with the allocation witness on the callback
   every other plugin in this family carries. `stop` → `start` and `disposeBuffers` against a
   running clock are covered by `tests/stream.rs` and the DLL leg, which is not the same as a
   DAW doing it a hundred times. A reader is now part of that: `stop` joins its clock and drops
   its reader slot, and the rate-change path that rebuilds the resampler is tested by handing a
   receiver a page whose producer went away.
3. A producer that starts *while* a host is already running is staged inside one process — the
   host opens, gets silence for four blocks, a producer appears in the page, and the following
   blocks are the tone (`tests/receive.rs`) — and what that leaves out is two processes: the
   same sequence with the rack as a separate program that a reader cannot alias.
4. The CI legs: a `nice-azo` suite in `tools/gate-plan.py` and the matching step in
   `.github/workflows/gate.yml`, plus a line in `.githooks/pre-commit`. Until then the planner
   calls this member a stranger and runs everything for any change that reaches it, which is
   safe and wasteful rather than wrong. Whatever that suite grows, the legs that load the built
   DLL have to run from a `--target-dir` outside the repository: measured on the machine this
   device is for, an executable standing inside a source tree is refused the registry write
   `what_a_user_chooses_is_what_the_next_host_is_offered` needs, so the default `target\` would
   carry a permanently red leg for a reason that is not the driver.

## The two threads, and what keeps them off each other

`guarded` assumes one thread is inside the vtable at a time — the apartment rule — and an
instance also has a clock thread. The answer is not a lock around `State`: it is that `start`
*moves* the whole audio path into the clock's closure, so after that line one thread owns the
halves, the bus handle and the host's callbacks, and the vtable's thread owns none of them. What
survives the move is `Arc<Shared>`, two atomics, because `getSamplePosition` is called from a
host's UI thread while a block is in flight.

Three things make the move safe rather than merely convenient, and each is at a named line:
`Clock::start` is the only construction path and requires `Send + 'static`; `Clock::drop`
**joins** the thread instead of detaching it, so after it returns the clock thread does not exist;
and `State`'s destructor drops the clock before the halves and the mapping it writes through,
which matters because Rust drops fields in declaration order and a host is allowed to release its
last reference without calling `disposeBuffers`.

The one `unsafe impl Send` in the chain is `bus::Bus`'s, over a mapped address: the compiler
audits the rest, and what it cannot see is why an address in a page another process maps is not a
second owner. `x86_64-pc-windows-msvc` has no ThreadSanitizer, so the claim in this section is
*reasoned and tested*, not verified by a race detector, and `tests/clock.rs`'s second test is as
close to the latter as this machine gets.

## Milestones to a working device

| # | Step | Proof |
| --- | --- | --- |
| 0 | The declarations, the state machine, the bus, the clock, the registration, the CLI | `cargo test -p nice-azo`, and `tests/in_process.rs` against the built DLL |
| 1 | `createBuffers` for the feeding side, the `Bus` handle, the clock owning the audio path | **done, and run on the machine it is for**: `tests/stream.rs`, `tests/clock.rs`, the DLL leg cutting real buffers and reading the bus back, and the rack with `asio_second_device` = `Nice Azo` feeding the shared page — 48 000 Hz, 64 frames, 2 629 blocks across seven `watch` lines with the heartbeat never older than 1 ms. What that does *not* establish is in the two gaps below |
| 2 | The reader side: `consume::link` wired to `bufferSwitch`; OBS selects `Nice Azo` | **done, including the third party.** Everything this machine could stage was staged first: 48 000 Hz in, 44 100 Hz out, both channels at 1 000.0000 Hz and 0.899995 / 0.399998 of the published amplitudes, two hosts on two clocks off one bus, silence before a producer exists and the tone after it appears (`tests/receive.rs`, `tests/in_process.rs`). Then OBS 33.0.3 was asked, and it took a reader slot on a page a real rack was feeding: `producer 7528 · 48000 Hz · 64 frames · 580710 blocks · -23.4 dBFS`, `reader 48064: 37165376 frames, 64 behind (1.3 ms), 0 slips, 64 silent`, both lines from `nice-azo-ctl watch` in the same breath. One block behind, no slips. (That line's `37165376 frames` is the slot's cursor - a position, 37 165 376 against a bus that had published 37 165 440 - and not a quantity; the quantity is the leg's measured **144 000 frames in 3 000 ms**, 48 000 a second exactly.) The header's level moved from -48 to -22 dBFS as the rack played, and OBS's own meter stood at about -26 dBFS while it played. Every instrument on this side of the bridge has now agreed, and none of them is a loudspeaker |
| 3 | Teardown and rate/size changes under a live host | Reaper and OBS open and close it 100×, no leaks, no `STATUS_…` |
| 3b | The device's own application: `crates/panel`, started by a host's Control Panel button | **built, and run by a host**: OBS's ASIO dialog started `nice-azo-panel.exe` with the `--dll` flag only the driver passes, and the window's own verdict line read `MATCH` - registered file and launching file agreeing on the same bytes and hash. What is left is this machine's policy rather than the panel's: the two settings have been written and read back by a leg (`what_a_user_chooses_is_what_the_next_host_is_offered`) and refused to a freshly built binary from a shell here |
| 4 | Ship: `install` in the release layout, an uninstaller, the delay number in a panel | a user can answer "how late is my OBS" without a spreadsheet |

Two things the feeding side was proven *without*, both now in the page — written down here rather
than quietly fixed, because the first version of this file claimed the second one existed:

* **Nothing in the bus used to say what the audio is.** `watch` printed a pid, a rate, a block size,
  a block count, an age, takeovers and readers — no level, so a rack silently copying silence looked
  from `watch` exactly like a rack copying a guitar solo. `Header::level` is now a per-channel peak,
  stamped by the same call that moves `Header::written` and *before* it, so a reader that acquires a
  new frame count also sees the level belonging to that block; `nice-azo-ctl watch` prints both sides
  in dBFS, `-inf` for digital silence. It is a meter and not a hash: it says how loud the last block
  was, not that the samples are the rack's. Only a reader can be the proof of that, which is
  milestone 2.
* **The overload count used to be process-local.** `stream::Shared` counted it and `kAsioOverload`
  carried it to the host, and that was all — `watch` could not print it. `Header::overloads` is
  incremented on the same path, so a producer dropping blocks is now visible from outside the process
  that is doing it, and `watch` prints the line when it is non-zero.

Both joined the header as version 2, which widened it to two cache lines: `tests/bus.rs` asserts the
size, the offsets of `level` and `overloads`, and that a page whose version word says 1 is *refused*
rather than read — the machine where a DAW still has last month's DLL loaded and `nice-azo-ctl` is
new is exactly the machine where reading old padding as a level would produce a plausible lie.

The `Bus` handle moved from milestone 3 to 1 while milestone 1 was being written: the clock
thread cannot own a borrow of a page `State` owns, so there was no way to build the tick without
it. `tests/bus.rs` says what that bought — the publish/read round trip it used to call
untestable in one process is now an ordinary test.

## How to see what a host asked for

A driver of this shape spends its life inside somebody else's process, so the question "what did the
host actually ask for" needs a route out. `createBuffers` writes the answer on the way in, before it
decides — `Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1` — because the host's own
log ends at something like "can't create i/o buffers" and `getErrorMessage` is one 124-byte sentence.
There are two routes, and on the machine this was debugged on only one of them works.

**`OutputDebugStringW`, read by `nice-azo-ctl trace`.** The right route: free when nobody is listening,
no configuration, and it reaches DebugView and WinDbg. `win::debug::Listener` is a monitor for it — the
four named objects, `DBWIN_REQUEST` as a *semaphore* with initial count one, `DBWIN_READY` as an event,
registered global-first and falling back to the session, and `trace` prints which one it got before it
waits for anything, because an empty window is only evidence once you know which window it is.
`tests/debug.rs` writes the writer's half of that protocol by hand and passes, so the protocol is not
what is in question. What is in question is `kernel32`'s half, and on 10.0.26300 it carried nothing for
any monitor:

| monitor | namespace | writer | line arrived |
| --- | --- | --- | --- |
| `trace`, elevated | global | PowerShell in the same session | no |
| `trace`, elevated | global | a fresh process, filter off | no |
| `trace`, medium IL | session | a long-lived process | no |
| `trace`, medium IL | session | a fresh process whose first act is the write | no |

Elevation cost as much as it bought: a medium-IL process could open a High-IL monitor's
`Global\DBWIN_READY` and `Global\DBWIN_BUFFER2` but `OpenSemaphoreW` on `Global\DBWIN_REQUEST` answered
`ERROR_ACCESS_DENIED`, so an un-elevated writer cannot take the token from an elevated monitor and
concludes there is no monitor at all. Whether that is the build, this machine's policy, or how these
objects were made is not established by the table; what is established is that a driver whose only trace
is `OutputDebugString` cannot be debugged here, which is not a state to ship in.

**A file the user names, read by `nice-azo-ctl log`.** Every line `win::trace` writes also goes to the
path in `NICE_AZO_TRACE`, stamped with the local time and the writing pid so it lines up with a host's
own log (`src/log.rs`). Three rules hold it in check: the path comes only from the user's environment,
so a DLL in a stranger's process decides nothing about where that person's data goes; nothing in the
audio path calls it — `win::trace` has five call sites, all of them in `createBuffers`, in `start`, or
in the panic guard, and none of them is in `stream` or `consume`, which is the invariant to keep rather
than a performance note about how fast one write is; and it is append-only, so two hosts sharing a file
cannot truncate each other.

```powershell
setx NICE_AZO_TRACE "C:\Users\you\AppData\Local\Temp\opencode\azo.log"   # then start the host
.\target\release\nice-azo-ctl.exe log --follow                            # and read it
```

`setx` writes the user scope and broadcasts `WM_SETTINGCHANGE`, and that broadcast reaches the running
Explorer, which is the process that starts a host from the Start menu: measured here by setting a marker
value and having Explorer run a batch file that dumped its own environment, which showed the value,
while the shell that had run `setx` did not have it. A host already running when the variable is set
does not see it, so the host has to be restarted — and `log` says so rather than printing an empty
window: with the variable unset it prints how to turn the channel on, and with the variable set and no
file yet it prints that the driver has not traced anything since.

## The control panel

`crates/panel` is a Frost application - `nice-azo-panel.exe`, about 10 MB, with wgpu and winit behind
it - which is why it is a separate executable and not a dialog in the DLL: a driver that opened a
window would be a driver that owns a message loop inside somebody else's apartment, and a DLL that
links wgpu is a DLL that five stranger processes have loaded for the sake of one screen. So
`controlPanel` finds `nice-azo-panel.exe` beside itself, starts it with the DLL's own path as
`--dll`, and answers `ASE_OK` (`win::object::launch_panel`). The panel needs nothing from the host
after that: everything it shows is in the registry, in the shared page, or in a file.

Four readings, chosen for the four questions this device actually generates:

* **What is installed** - `HKLM\SOFTWARE\ASIO` (`win::register::status`) and, for every artifact the
  screen can name - the DLL that started this process, the one the registration names, the one
  beside the panel's own executable - its size, its age, and its SHA-256. The verdict line compares
  the hash of the DLL that opened this window with the one a host would load, because *those two
  being different is the answer to "why did my change not take effect"*, and no other number on the
  screen can answer it.
* **Right now** - the bus, by looking at it: `win::section::Peek::look` then `bus::report`, never
  `Section::open`, so opening a panel cannot take the producer's lease or move a reader's tail.
  Producer pid, rate, block size, blocks written, age, epoch, takeovers, overloads, level per
  channel in dBFS, and one line per reader with how far behind it is and whether it has ever been
  handed silence.
* **Who has it open** - every process on the machine with `niceazo.dll` mapped (`crates/panel/src/
  hosts.rs`: `EnumProcesses`, then `EnumProcessModulesEx` per process, then the name). This is the
  reading that finds a host that refused to close, and the panel prints what the walk could not read
  beside what it could: a walk that was denied is not a proof of nobody.
* **What the next host gets** - the two numbers in `settings`, editable, next to the numbers a
  running host was actually given. Both, because those two are allowed to differ and a panel that
  showed only one of them would be lying about a live device. Writing them is the only way to change
  them: `install` deliberately does not touch them, so the panel is what a person uses.

`--once` prints exactly what the window draws and exits without touching the GPU - which is what
makes the numbers assertable rather than merely visible - and `--module <name>` points the mapping
walk at some other DLL. Three clocks, not one: 5 s for hashes, 0.5 s for the bus and the settings,
2 s for the process walk, because those three readings have three costs and three timescales on
which they actually change.

What has **not** been run: nothing about the launch path any more. A host's Control Panel button has
started this program on the machine the driver is registered on, and the screen it drew is the
evidence: its first line names `--dll C:\…\target\release\niceazo.dll`, a flag only the driver passes,
and its verdict line reads `MATCH` - the registered file and the launching file agreeing on 386 560
bytes and `sha256 633ccc53b85e90c1`. The driver half was already proven separately, by
`pressing_the_control_panel_button_starts_a_process`, which names a `cmd.exe /c mkdir` through the same
`NICE_AZO_PANEL` the driver reads and asserts both `ASE_OK` and the directory it was told to make. The
window has been looked at twice: the first capture found a plate one row shorter than the rows it
measures, and a line-break width guessed instead of measured (Fira Code's advance is 1200/2000 em, so
580 px holds 61 characters), and both were corrected before the second.

The mapping walk found something worth more than the panel it lives in. On the run a host started, it
printed **"nothing on this machine has niceazo.dll mapped"** with `refused 0`, on the screen as the
line above it said a driver had opened this window - a self-contradiction, and a dangerous one, because
that sentence is what tells a person it is safe to replace the file. The reason: this process's
`EnumProcesses` **and** its `CreateToolhelp32Snapshot` both returned 53 process ids, while
`NtQuerySystemInformation(SystemProcessInformation)` - what `Get-Process` is built on, asked from
another process in the same second - returned **327**, naming the OBS that had the driver mapped. Both
of the APIs the walk trusted document themselves as complete, and neither reports being filtered. So
the walk now asks all three, walks the union, and prints all three counts; the sentence about absence
is reserved for when the three agree *and* the walk looked at everything they mention, and where they
disagree it says so and calls the finding "not seen" rather than "not there". Measured afterwards: all
three return 52 from a process built here, `reg.exe` and `powershell.exe` write `HKCU\Software\Nice
Azo` freely and enumerate 327, and freshly built binaries from this workspace are denied that write
outright - so the filtered view and the denied registry write follow the *binary*, not the account.
That is a fact about this machine's security policy rather than about the driver, and it is why the
legs below are recorded per build directory instead of as one number.

The last loophole closed itself, in a sentence. With all three lists agreeing at 53 the walk would
still have been able to claim absence - and a view can be filtered consistently, so agreement is not
proof. So the walk also asks two questions that need no API to agree with anything: **is my own pid in
the list** (every one of these APIs is documented to include the caller), and **is the process that
started me in it** - because a panel opened by `controlPanel` has a parent that is executing the driver
at that instant and therefore *provably* has it mapped. Measured, with a producer on the bus and the
panel reading it from another process:

```text
bus:      producer pid 33204, 48000 Hz, block 64 frames, 3800 blocks written, 0 ms old, epoch 1,
          takeovers 0, overloads 104, level -inf/ -inf dBFS in a 266240 byte view
mapping:  pid  33204  in_process-0657172ff359f50b.exe   15 modules
mapping:  looked at 52, read 51, refused 0, other bitness 0
mapping:  process lists from this process: EnumProcesses 53, Toolhelp 53, SystemProcessInformation 53
mapping:  the process that started this panel (pid 33648) is in none of those lists, so they are not
          the machine's list - this walk is being shown a filtered set, and an absence in it means
          nothing
```

Two things in one reading: the walk **found the host** - it names the process that has the DLL mapped,
which is the whole point of it - and it refused to trust its own list, because the process that started
it was not in there. The leg that makes that reproducible without a DAW is
`a_producer_that_keeps_going_long_enough_to_be_looked_at`: it opens the device, starts it, and holds it
for `NICE_AZO_HOLD_MS` (twelve seconds) so a second process - the panel, or a person with one open - can
catch it mid-flight. Every other leg that starts a stream finishes in milliseconds, which is long enough
to assert a block count and far too short to be looked at.

## Verification: which legs ran, and which did not

Run on this machine, Windows, x86-64, rustc 1.100.1:

* `cargo fmt --all --check` — clean.
* `cargo clippy -p nice-azo --all-targets --features ctl,self-probe -- -D warnings` — clean. The
  crate carries one `#![allow(linker_messages)]`, explained at its door: MSVC's LNK4104 advises
  making `DllGetClassObject` and its three siblings PRIVATE, and a COM server that does not export
  them by name cannot be created at all.
* `cargo doc -p nice-azo --no-deps` — no warnings. It matters more here than elsewhere: half the
  prose in this crate describes `nice-common`'s host, and `nice-common` is a dependency only for
  `resample::Monitor` (`default-features = false`, `features = ["standalone"]`) and, under
  `self-probe`, its azo transport — never for its ABI types. So those references stay code spans
  rather than links, which is also what keeps a rename in `nice-common` from being a documentation
  failure here.
* `cargo test -p nice-azo` - 56 passed, 12 ignored. No feature is needed for any of them.
* `cargo build --release -p nice-azo --features ctl` then
  `cargo test -p nice-azo --release --test in_process -- --ignored --test-threads=1` - 11 passed,
  against the release DLL, one at a time because a process gets one set of ASIO callbacks. It finds
  the DLL by walking up from its own executable, so it works whatever `--target-dir` says, and the two
  directories it was run from are recorded separately because they do not measure the same thing:
  * **From `--target-dir "%LOCALAPPDATA%\Temp\opencode\azo-target"`: 11 passed**, against the DLL built
    there. That directory has no `nice-azo-panel.exe` beside its DLL, so this is the run that sees
    `controlPanel` answer `ASE_NotPresent`.
  * **From the workspace's own `target\release`: 10 passed, 1 failed.** The registration points here, so
    this is the first time the ten legs met the DLL a host actually loads - after OBS released it, and
    `nice-azo-panel.exe` was built beside it, which is what makes `controlPanel` answer `ASE_OK` from
    this directory. The failure is `what_a_user_chooses_is_what_the_next_host_is_offered`, on
    `RegCreateKeyExW: Access is denied`, and it is this machine's policy refusing the write. What
    decides is the directory the executable runs from, not how newly it was built: a 30-line program
    that loads no driver is refused `ERROR_ACCESS_DENIED` for this key and for a second key with no
    space in its name, and refused writes to `LOCALAPPDATA`, `APPDATA` and `TEMP` as well, while the
    identical bytes succeed from the repository's parent, from elsewhere in `Documents`, from
    `C:\Users\Public` and from `%TEMP%`. The working directory makes no difference, and a PowerShell
    started from the Start bar reproduces it, so the policy is the directory and not the shell -
    while `reg.exe`, which lives in `System32`, writes the same key from either. The leg now says
    that in its own failure message rather than letting a policy look like a driver bug, and the legs
    that load the built DLL belong in a `--target-dir` outside the repository for this reason.
    Re-measured here with nothing feeding the device: the workspace run is 10 passed and 2 failed, the
    second failure `a_reader_that_keeps_going_long_enough_to_be_looked_at` meeting its own stated
    precondition - a reader claims its slot on the clock thread only once the page names a producer,
    and with no producer the page has not even been formatted, since `Writer::claim` in `bus.rs` is
    the only thing that writes a header - while the same legs built outside the repository are 11
    passed and 1 failed, that one the reader leg.
  Two of them need the bus to themselves (they claim the producer's lease, and a lease is only
  taken from a producer that stopped beating), so the order on a machine with a rack running is: these,
  then the rack, then the reader leg. That ordering was measured rather than reasoned about. With the
  rack producing, the feeding leg fails at its own `createBuffers` with `INVALID_MODE` - the device
  refusing to take a lease that `pid 7528` already holds, which is the behaviour being correct - and
  with a second host reading, the leg that asserts one reader row finds two. Neither failure said so
  in words until today: both now read the other tenant off the page and print it (`who_is_on_the_bus`
  in `tests/in_process.rs`), so a machine that is not idle reports that instead of leaving a
  `left == right` diff for a person to explain. The twelfth leg,
  `a_reader_that_keeps_going_long_enough_to_be_looked_at`, is the one written to coexist rather than
  to own the bus: it takes a reader slot, not the lease, and it was run beside a live rack, printing
  `advanced 144000 frames in 3000 ms as reader 45632 - the slot's cursor now sits at frame 4534687424
  against the bus's 4534687424 (48000 Hz, 70854491 blocks published), 0 behind, 0 slips, 64 silent
  frames`. The one written for the OBS failure is
  `a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink`, and the file-trace leg is
  `what_a_host_asked_for_reaches_the_trace_file`.
* The two legs written with the panel, both in that same run.
  `what_a_user_chooses_is_what_the_next_host_is_offered` writes the two numbers, opens a *second*
  driver object the way a host does, and reads back `getBufferSize`'s preferred size and
  `getSampleRate`'s answer - 192 frames and 96 000 Hz where the defaults are 64 and 48 000 - while
  asserting that min, max and granularity did not move, because a choice is not a change of what the
  device can do; it then puts the machine back as it found it and asserts that it did.
  `pressing_the_control_panel_button_starts_a_process` is the launch, proven rather than assumed:
  `NICE_AZO_PANEL` names a command instead of the panel, the leg calls `controlPanel`, and the
  evidence is the directory that command was told to make. The bus is untouched by it, which is the
  other half of the claim.
* `cargo test -p nice-azo-panel` - 16 passed: the three published SHA-256 examples (including the
  million-byte one, which is what proves the multi-block path), the wrap's character boundaries, and
  the five sentences the process walk is and is not allowed to print - including the one that started
  as a false "nobody has it" on the screen a host opened, which is now a test with 53 ids against 327
  in it, its counterpart proving the honest sentence is still *reachable* once the idle process is
  accounted for, and the two completeness checks that need no API to agree with anything (a list
  without its own caller, and a list without the parent that started this process). The panel's hash
  was then
  cross-checked against an implementation with nothing in common with it:
  `Get-FileHash -Algorithm SHA256` on both DLLs agreed with `nice-azo-panel --once` to the last
  character printed (`03e4e8e1fbebe093` and `8a845b116df3a55d`).
* **The panel was reading a copy of the page, and said so in a sentence that blamed the page.** Its
  first run beside a real producer - `nice-rack.exe`, pid 7528, 92 026 blocks published, -53.6 dBFS on
  both sides, `nice-azo-ctl watch` printing all of it correctly in the same second - printed: "there is
  a page under the device's name and it is not a bus: **the section is not 64-byte aligned**". The page
  was aligned. `bus::Region` requires 64-byte alignment, because that requirement is what makes its
  counters safe to read while a producer is writing them, and the panel had been copying the mapping
  into a `Vec<u8>` before reporting it. A `Vec` is aligned as far as the allocator cares, which is not
  a rule but a coin toss, and the coin had been coming down right for every leg until a machine with a
  producer on the bus turned up. Fixed by reporting `Peek::view()` where it is mapped
  (`crates/panel/src/main.rs`, `read_page`), and pinned by a leg that cannot pass the old way:
  `the_live_page_is_read_at_the_mapping_and_not_at_a_copy_of_it` maps the real name, calls the panel's
  own reader, and refuses any sentence that mentions alignment - the only two candidates being a
  mapping and a copy of one, which is what makes the assertion specific rather than rhetorical.
* **The whole bridge, run by hand because no leg can be the loudspeaker.** With the rack playing
  through its `Second output` = `Nice Azo` and OBS holding an `ASIO Input Capture` source:

  ```text
  bus     producer 7528 · 48000 Hz · 64 frames · 580710 blocks · 0 ms ago · -23.4 dBFS / -23.4 dBFS
          reader 48064: 37165376 frames, 64 behind (1.3 ms), 0 slips, 64 silent
  ```

  `7528` is `nice-rack.exe` holding the producer's lease, `48064` is OBS in a reader slot, one block
  behind and no slips. The quantity, as distinct from the position, was measured by the leg written for
  it: **144 000 frames in 3 000 ms**, which is 48 000 a second exactly, ending `0 behind, 0 slips`.
  The transcript above printed `37165376 frames` for that slot, and this file repeated the mistake for
  one commit: that number is the slot's *cursor*, a position in the bus's own frame space - the bus had
  published 580 710 blocks of 64, which is 37 165 440, so OBS was sitting exactly one block off the
  newest frame. It is not 37 million frames through a cable, and `watch` no longer invites that
  reading: the line now says `reader 48064: at frame 37165376, 64 behind (1.3 ms), …`. The header's
  level moved from -48 to -22 dBFS as the
  programme moved, and OBS's own `ASIO Input Capture` bar stood at roughly -26 dBFS in the one reading
  taken while the rack played - agreement with a page reporting -20 to -28 dBFS in those minutes, not a
  trace of it. The levels had never been anything but
  `-inf` before this: every test host this repository can write publishes silence, so `Header::level`
  had only ever been proven to report silence honestly, which is a different claim and is now also the
  one about audio.
* `nice-azo-ctl trace` — the flag handling was run (`--every 1s` refused, `exit=2`, with the usage
  line; `--for 0` refused; `--for 2 --all` and `--grep "Nice Azo" --for 1` listened, printed which
  namespace they had registered in, and returned on their own). Both namespaces have now been sat in:
  un-elevated it reports `this session's namespace only`, elevated it reports `the global namespace`,
  and **neither caught a line**, from four writer shapes including a fresh process whose first act is
  the write. The table is under [How to see what a host asked for](#how-to-see-what-a-host-asked-for);
  `tests/debug.rs` covers the protocol itself and passes.
* `nice-azo-ctl log` and `src/log.rs` — the file channel's own leg,
  `the_file_trace_is_off_until_a_path_is_named_and_appends_when_it_is_not`, is part of the ordinary
  suite and passes: no variable means no file, a blank variable means no file, and two lines are two
  lines, each carrying a stamp and the writer's pid. `what_a_host_asked_for_reaches_the_trace_file` in
  `tests/in_process.rs` is the same claim from the other side, and it is the leg that says the channel
  works as seen by a host: it points the variable at a file, asks the built DLL for the four-buffer
  shape and the inputs-only one, and printed this back out of the file the DLL
  wrote, from inside the DLL's own process:

  ```text
  2026-12-28 16:44:08.747  pid  33992  Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1
  2026-12-28 16:44:08.747  pid  33992  Nice Azo was asked for 2 buffers at 64 frames: in0, in1
  2026-12-28 16:44:08.747  pid  33992  Nice Azo cut 2 input channels at 64 frames, 48000 Hz
  ```

  What that does *not* buy is the OBS answer: it proves the instrument works, not what OBS asked.
* `tests/scratch.rs` records a property of the development machine that cost an hour. Creating a file
  under `std::env::temp_dir()` from a test binary answered `Access is denied. (os error 5)` when that
  binary lived under the workspace's `target\`, and `Ok(())` when the same binary was built into a
  directory the harness approves for scratch — the same account, the same binary, twice in each
  direction. So a leg writing to the generic temp directory changes colour with where cargo was told
  to build, which is also the explanation for `cargo test -p xtask` failing with `PermissionDenied`
  under `temp_dir()/frost-release-notices-*`: an environment policy, not a bug in that crate. Legs of
  this crate write to `env!("CARGO_TARGET_TMPDIR")`, which works in both cases, and the leg asserts
  that it does.
* `nice-azo-ctl log` — run by hand in the states it can be in, with the exit codes: neither the
  variable nor a path, `exit=1`, and the message is the two-line instruction rather than silence;
  `--tail 5`, `exit=2` (`--tail` is not a flag it has) with the usage line; `--for 0`, `exit=2`; two
  paths, `exit=2`, because reading the last one quietly would mean printing a file nobody asked for;
  the variable set and no file yet, `exit=0` and the sentence that the driver has not traced anything
  since; and `--follow --for 8` against a file to which two lines were appended after it started, which
  printed the pre-existing line and both appended ones and then stopped on its own. Its parsing was
  caught out by nothing except my own probe: quoting a path with a space through `Start-Process` needs
  the quotes inside the argument string, and when they were missing the command was right to answer
  `… is a second file`.
* `cargo check -p nice-azo --target wasm32-unknown-unknown` — clean. Nothing in the portable part
  of the crate reaches for a handle, a timer or the clock.
* `cargo check --workspace --all-targets` — clean, with `RUSTFLAGS=-Ctarget-cpu=x86-64-v3`, which
  the vendored `NeuralAmpModeler-rs` build script demands of anything that builds it and has
  nothing to do with this crate.
* `nice-azo-ctl status` and `install --print` — run by hand; the first reads `HKLM` and the
  shared page and prints what it finds, the second only renders text.
* `install` itself, elevated, on this machine — which is the one thing a checkout cannot do for
  you, because `HKLM` needs an elevated prompt and this repository's own host reads only
  `LOCAL_MACHINE`. Registered at `target\release\niceazo.dll`, and `status` reads all four values
  back.
* `cargo test -p nice-azo --features self-probe -- --ignored` — 3 passed, after two rounds of
  fixes below. This is `nice-common`'s azo transport, the host the rack runs on, loading the DLL
  out of the registered path and asking it the questions a settings panel asks: rates
  `[44100, 48000, 96000]`, ladder `[32, 48, 64, 96, 128, 192, 256]` on both sides, a preferred
  block of 64, `driver_rate 48000`, two input channels, and a stereo pair at each of the three
  rates. `status` afterwards still said the bus was idle, which is the point of the third test:
  a capability query must not disturb a device a live stream is using. That leg was run against
  the `status` of the time, which created the page it had come to look at; what it prints has
  since been split three ways, below.
* `--release` as well as debug, because a host loads the release artifact: built with no
  `RUSTFLAGS`, since setting that variable *replaces* the workspace's `+crt-static`
  (`.cargo/config.toml:1-2`) rather than adding to it, and a DLL loaded into somebody else's
  process is the last thing that should link the CRT dynamically.
* The live leg, on this machine: the rack running on a Komplete Audio ASIO driver with
  `asio_second_device` = `Nice Azo` and `asio_second_output` = the pair starting at channel 1, and
  `nice-azo-ctl watch` reading the page from another process. It printed `producer 35508 ·
  48000 Hz · 64 frames · … blocks · 0-1 ms ago`, the pid being the `nice-rack` that owns the
  stream. 64 frames at 48 kHz is 1.3333 ms a block, `watch` waits 500 ms, so the delta between
  two lines is 375 blocks: seven consecutive deltas were `376, 375, 376, 375, 376, 375, 376`, a
  mean of 375.6 of which the 0.6 is the cost of printing. 2 629 blocks with no heartbeat age over
  1 ms and no takeover suffix. That run was on bus version 1, which had no meter and no shared
  overload count, so `watch` could only print the arithmetic.
 * The same leg after the rack was restarted on the version-2 driver, which is the first time any
  of it was visible from outside the process that made it: `producer 34996 · 48000 Hz · 64 frames ·
  … blocks · 0-1 ms ago · -55.9 dBFS / -55.9 dBFS`, with the meters moving with what the rack is
  actually playing — it read −48.9 dBFS at one point and −55.9 at another, and digital silence as
  `-inf` when the rack was quiet — and `203 overloads` on a producer that had been up 4.5 seconds.
  Those overloads are this device's own clock arriving more than a third of a block late on ~6 % of
  ticks: 1.3333 ms is a short period to hold on Windows alongside whatever else the machine is
  doing, and the blocks all arrive. It is the first number to look at if a listener reports wobble,
  and it is a number now rather than a guess.
 * **The cross-process read**, which is milestone 2's proof and the reason the two reader-table
  bugs above exist: `cargo test -p nice-azo --release --test in_process -- --ignored --nocapture
  a_host_reading_the_inputs`, with the rack running. That process is not the rack, cannot see the
  rack's memory, and named inputs on the registered DLL. Forty runs in a row on the final build,
  forty passes: each read 1 664 frames in 35 ms — the host's own 128 frames every 2.7 ms — with
  `slips 0`, at most 256 frames of cold-start silence, and 0 to 128 frames between the rack's newest
  published frame and the frame that host had reached, against the 10.67 ms `getLatencies` answers
  for that direction. `watch` saw them come and go:
  `reader 38916: 723008 frames, 192 behind (4.0 ms), 0 slips, 192 silent`.
 * **The time `status` said `idle` about a rack that was feeding.** The rack was up and the page
   was alive — a run minutes later printed `producer 7940 · 48000 Hz · 128 frames · 218 194 blocks
   · 1 ms ago · -48.6 dBFS / -48.6 dBFS` — and the same command, in the same non-elevated shell,
   had said `bus idle: no application has opened the device yet` a few minutes before that. Same
   session, same account, same `Local\NiceAzo.Bus.1`, so it was not two pages: that run had landed
   **between streams**. An Apply drops the old stream, then builds a device snapshot by enumerating
   every ASIO driver in the registry, then opens the new one (`nice-rack/src/runtime.rs:2383-2416`),
   and the page is alive only while some process holds it, so for part of that window the bus is
   genuinely nowhere. The header dates the replacement: 218 194 blocks × 128 frames ÷ 48 000 is 582
   s of published audio, against a `status` read at 12:12:33, which puts this stream's first block
   at 12:02:51 — five seconds before the settings file was written, which is the Apply. How much of
   that gap the bus is missing for is not measured, and it would be `nice-rack`'s enumeration that
   spends the time rather than this crate.

  Two things came of it, both about the tool rather than the driver. `show_bus` had been calling
  `Section::open_or_create`, so it *created the page it had come to look at*, and could not tell
  "nobody has the device" from "the rack is between streams" from "this program is alone in a
  session of its own" — all three printed one sentence. It now reads through `Peek::look`, which
  cannot create and has no writable accessor at all, and says which of the three it found. And
  `watch` now takes `--every <milliseconds>` and `--for <seconds>` and refuses the flags it does not
  have: `watch --every 1s --for 6s` was accepted, ignored and run forever, which is how the
  afternoon this note comes from began.

  Run against the live rack: `status` (the producer line, unchanged), `watch --every 1s --for 6s`
  (refused, `exit=2`, one sentence and the usage line), `watch --every 500 --for 2` (fifteen lines,
  stopped by itself). And with the rack down, in the hour after, every state the split was made for
  printed in front of somebody:

  ```text
  bus     none: no process in this session has the device open. …
  bus     open, no header: something holds the page and nothing has published a block. …
  bus     the section is 65536 bytes, this bus needs 262784
  bus     producer 7940 · 48000 Hz · 128 frames · 303331 blocks · 0 ms ago · -48.2 dBFS / -48.2 dBFS
  ```

  The third of those was a bug found by going looking for the second. A page of the wrong size is
  ordinary on this machine — an older driver still loaded in a host is the case `bus.rs`'s version
  check exists for — and `Peek::look` had been mapping `SECTION_BYTES` of it, which fails, so
  `status` died with `Error: "MapViewOfFile returned nothing"` and `exit=1`. Both it and
  `Section::open_or_create` now map the whole object, ask `VirtualQuery` how large the view is, and
  say what they found: the tool prints a size mismatch as a state, and the driver's refusal names the
  page and both sizes rather than a null pointer. The two states that need a held page were staged by
  hand — `CreateFileMappingW` on `Local\NiceAzo.Bus.1`, first 65 536 bytes and then 262 784 of zeros,
  with `status` run against each — and the rack's own gap is the one nobody has caught on the wing.

 * **OBS could not open the device, and its log said nothing about why.** OBS 33.0.3 with
   `obs-asio.dll` 3.2.1 has an *ASIO Input Capture* source set to `Nice Azo`, and the whole of its
   report is `asio-input: Can't create i/o buffers` — four times today, at 11:59:35.070, 12:03:40.832,
   14:58:35.470 and 16:26:52.717. Only the last of those four can be pinned to a driver: OBS pid
   33196 started at 16:26:51 with `tmp\frost\target\release\niceazo.dll` in its module list, and that
   file had not been touched since 15:15:51, so the image it mapped was the current build rather than
   a survivor of an earlier one — and it still refused. Its scene listing, printed moments after the
   second failure, has exactly one enabled `asio_input_capture` source (`ASIO Input Capture`, the one
   the scene file maps to this device); `Nux` and `Jack` are both disabled. Before anything more is
   concluded from any of them, what the log does and does not say:

   * **no line in any OBS log names this device.** None of the three failures carries a device name,
     and `Nice Azo` appears nowhere in the log — not in a `Starting (…)` line, not anywhere. The
     only ASIO device OBS reports opening in these sessions is `NiceRack ASIO (x64)`, which it has
     opened successfully in every session since 2026-11-18, and that is a *different driver*:
     `HKLM\SOFTWARE\ASIO\NiceRack ASIO (x64)` → `{7A4E1C93-…}` →
     `Documents\rust\frost\target\debug\niceroute.dll`, another workspace and another crate. The
     device names in that log are the names the drivers report, since that CLSID key carries no
     description either.
   * the attribution is therefore circumstantial, and this is the evidence for it: the scene
     collection OBS had loaded (`basic\scenes\Untitled.json`, saved at 14:58:35 and again at
     14:58:50, both saves identical) maps the enabled source *ASIO Input Capture* to
     `{"device_id": "Nice Azo", "route 0": 0, "route 1": 1}`; at startup that same source printed
     `Starting (NiceRack ASIO (x64))`, so the switch to `Nice Azo` was made during the session;
     `niceazo.dll` was mapped into the OBS process when its modules were listed, which it is not
     unless something called into it; and the registration is complete, which `status` reads back —
     `HKLM\SOFTWARE\ASIO\Nice Azo` with `CLSID` `{7A5C1E30-…}` and `Description` `Nice Azo`, whose
     `InprocServer32` is `tmp\frost\target\release\niceazo.dll` with `ThreadingModel` `Apartment`.
   * which bytes that process was running is not recoverable. It lived from 11:59 to 14:58 and the
     file it loaded has been rewritten since — the artifact on disk carried 12:30:59, then 14:59:58,
     then the build this change is in — and a mapped image keeps running from what it loaded,
     whatever the file says now. So "OBS was holding an old driver" can be neither confirmed nor
     ruled out for the 14:58 attempt; what follows from it is only that the retry has to be done by
     a process started now. It has been: the 16:26 session above started after the file was last
     written, so for that attempt the caveat does not apply, and it is the one the sentence above is
     about.

   What is established about the failure itself, in that order:

   * the plugin is a JUCE host. Not a guess: `obs-asio.pdb`, next to the DLL in
     `C:\Program Files\obs-studio\obs-plugins\64bit`, names `juce::ASIOAudioIODevice::refreshBufferSizes`
     and friends; and the sentence above is verbatim `juce_ASIO_windows.cpp:603`, the `else` of
     `if (err == ASE_OK)` after JUCE's *second* `createBuffers` attempt (line 494, then line 502
     with the preferred size). One other sentence from that log, `No device is connected to the
     PC.`, which OBS printed for ReaRoute, is *not* in that file as it stands today — grepped,
     1677 lines — so it belongs to the plugin or to an older JUCE, which is worth knowing before
     any of the line numbers above are read as the installed plugin's own. If the failing source is
     the one naming this device, the fatal call is `createBuffers`.
   * the buffer size is not it, which is the obvious guess and wrong: JUCE's `readBufferSizes`
     (848-889) substitutes the driver's preferred size whenever the requested one is off the
     ladder, and the ladder this device answers with is `32..256, preferred 64, step 1`.
   * JUCE's own probe, `createDummyBuffers` (1038-1074), names `jmin(2, inputs)` inputs **and**
     `jmin(2, outputs)` outputs in one call for every device, and this device answers `getChannels`
     with two and two because naming the outputs is how a host feeds the bus. So the probe names both
    directions,
     which is the shape this driver used to refuse and now grants as a reader plus a labelled sink.
    `tests/in_process.rs`'s
     `a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink` is that call transcribed against
     the built DLL: `OK`, the two inputs carrying whatever the rack publishes, and output halves that
     swallow whatever the host writes into them, which is the whole of the difference from a loopback.

   **That argument is over: OBS's own `createBuffers` names both directions.** At 17:42:24.822, in a
   session started after `NICE_AZO_TRACE` was pointed at a file, the driver wrote down what it had been
   asked, three times, from OBS's own process:

   ```text
   2026-12-28 17:42:24.822  pid  13160  Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1
   2026-12-28 17:42:24.903  pid  13160  Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1
   2026-12-28 17:42:24.903  pid  13160  Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1
   ```

   pid 13160 is the OBS that wrote `2026-12-28 17-42-23.txt`, started at 17:42:23; its own
   `Can't create i/o buffers` follows the last request 21 ms later and `No device is connected to the
   PC.` 2 ms after that, and the scene listing 9 ms after that has one enabled `asio_input_capture`
   source. The rack was not running, and `nice-azo-ctl status` still reads `bus none` afterwards — the
   refusal happens above the step that maps the page, so an unmade page is what this path predicts and
   what it produced. So: the size is not it, the ladder is not it, the registration is not it. It is
   this device's both-directions refusal, answered to a host that names `in0, in1, out0, out1` every
   time, and the same call naming the two inputs only is `OK` against the same DLL.

   What is *not* settled is what to do about it. `Role::Both` is refused on purpose, and a refusal
   every ASIO host in OBS's world walks into is a device no OBS can open — which is a different
   sentence from the one this file has carried, and a change worth making deliberately rather than as
   a fix. And it is every host, not this plugin: OBS merged its own ASIO host upstream in
   `plugins/win-asio` (no JUCE, PR #12733), and it builds the same list —

   ```c
   long total_buffers = dev->total_num_input_chans + dev->total_num_output_chans;
   asio_device_reset_buffers(dev);            /* every input, then every output */
   err = ASIO_CreateBuffers(dev, dev->buffer_infos, (long)total_buffers, ...);
   ```

   — with the same retry at the preferred size, and with an ASIO *output* feature whose samples go into
   `infos[total_num_input_chans + outchan]` on the same instance that is delivering its inputs. So a
   host naming both directions is not confused, and answering it with "those outputs are not
   connected" is a claim about this device rather than a correction of that host. Both the refusal and
   its alternative have a price now, and which one to pay is an open decision, not a fix in waiting.

   **The decision, made the next evening: grant it, and say so in every place a person might look.**
   Refusing four buffers was the right first answer — a device that hands out a port and quietly loops
   it back has a cable inside it that nobody can see — but a refusal that every JUCE-shaped host walks
   into is a device no host can open, and the file had been carrying "which one to pay" for a day
   while OBS kept logging `Can't create i/o buffers`. So `Instance::plan` answers a host naming both
   directions with `Role::ReaderWithSink` (`driver.rs:69`, decided at `:313-315`, and the reasoning is
   in `driver.rs:160-170`): the inputs are served by an ordinary `Reader`, taking a reader slot and
   not the producer's lease, while the output halves are allocated, written back to the host, and kept
   in `State::sink` (`win/object.rs:82-89`) where the clock never looks at them.

   What makes this a grant rather than a lie is that the outputs stay *discoverable* and the discard
   stays *visible*:

   * `getChannels` still answers two and two. `Role::feeds()` is Producer only, `reads()` is
     Reader | ReaderWithSink, and `sinks()` names the third thing (`driver.rs:69-88`). Answering
     `2, 0` instead would have made OBS work and hidden the one direction a host can feed the rack,
     and the row `driver.rs:165-166` says that is why the four-buffer shape is the one that was kept.
   * `createBuffers` traces what it was asked and what it made of it, in words that survive a
     screenshot: *"also cut 2 output channels that GO NOWHERE: this host named both directions, so it
     hears the rack on its inputs and anything it writes to those outputs is discarded, not looped
     back"*.
   * `stop` reports what was thrown away: *"the 2 output channels this host was given discarded 3776
     frames of what it wrote there"*. The count is per channel-half and was itself a bug for one
     build: the first version counted half-buffers and printed "4 output channels". It is in the
     trace above and was fixed before this line was written.

   The proof is the one measurement that tells a sink apart from a loopback, because every other
   observation looks the same from outside: the leg writes a pattern into the four output halves,
   runs the clock for 150 ms, and fails if any of those frames moved. Silence in `out0` is what
   `Role::ReaderWithSink` promises, and `OK` plus silence is not something a `memcpy` could produce.

   **Run against the host it was built for.** OBS 33.0.3, the registered DLL at
   `target\release\niceazo.dll`, with `NICE_AZO_TRACE` pointed at a file:

   ```text
   2026-12-28 21:24:35.084  pid  48064  Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1
   2026-12-28 21:24:35.084  pid  48064  Nice Azo cut 2 input channels at 64 frames, 48000 Hz
   2026-12-28 21:24:35.084  pid  48064  Nice Azo also cut 2 output channels that GO NOWHERE: this host named
     both directions, so it hears the rack on its inputs and anything it writes to those outputs is
     discarded, not looped back
   2026-12-28 21:24:35.084  pid  48064  Nice Azo running: 64 frames per block, 48000 Hz
   ```

   and in OBS's own log, where `Can't create i/o buffers` had been the only answer all day:

   ```text
   21:24:35.096: asio-input: Starting (Nice Azo)
   ```

   Minutes later the same OBS was still holding a reader slot on a page `nice-rack.exe` was feeding —
   `reader 48064: 37165376 frames, 64 behind (1.3 ms), 0 slips` — with OBS's own `ASIO Input Capture` bar
   standing at about -26 dBFS while the rack played. That is agreement with a page reporting -20 to
   -28 dBFS in the same minutes, not a trace of it - and it needed a person with eyes, which is the
   shape of every one of milestone 2's remaining inches.

   ### Why the rack's meter and OBS's meter disagree

   They measure different quantities, and the difference is not the bridge's. The rack reports
   **true peak**, the crest of the reconstructed waveform (`nice-common/src/true_peak.rs`, whose own
   documented example at `:285-295` is a full-scale sine whose samples peak at 0.707: "a sample peak
   would report −3.01 dBFS, while the waveform it describes is at full scale"). This device reports
   the **peak sample of one block** — 64 frames, 1.33 ms, stamped immediately before the release store
   that publishes `written` so it always belongs to the newest block (`bus.rs:363`, `:490-492`). OBS's
   bar is its own mixer meter, drawn after its own pipeline with its own ballistics: a decaying bar
   with a falling peak-hold mark, which sits below the peak it saw a tenth of a second ago.

   What the bridge itself costs is a measured number rather than an argument:
   `tests/receive.rs:315` publishes 0.9 left and 0.4 right and asserts the reader's peak is within
   `0.95..=1.05` of what was published (`:372`, `:381`), with the reader at 44 100 against a 48 000 Hz
   bus — i.e. through the resampler. The same bound appears at `:505` and `:566`. That is 0.45 dB,
   against a meter disagreement of several. And on the live bus, this crate's own reader heard peaks of
   `0.03936261` (-28.1 dBFS) while the page's header was printing -27.1 and -28.2 dBFS a moment apart:
   two sample-peak views of the same frames, agreeing to about 1 dB.

   *One gap this exposes, left open on purpose:* the live-producer leg compares what a host heard with
   the header's level within a factor of 64 (`tests/in_process.rs:1503-1507`), which is a sanity bound
   written when no real producer existed. The ±5% bound exists only against a staged tone. Tightening
   the live one to match is worth doing now that real audio goes through it, and until then "what a
   host hears is what was published" is proven against a sine, not against a guitar.

   **Not run: that trace, with a line in it.** `win::debug::Listener` is the reader for the route —
   it registers `DBWIN_BUFFER2`, `DBWIN_BUFFER`, `DBWIN_REQUEST` and `DBWIN_READY` the way DebugView
   does, in the global namespace if this process is allowed to create one and in the session
   namespace otherwise, and `nice-azo-ctl trace` prints which of the two it got before it waits for
   anything. `tests/debug.rs` writes the writer's half by hand — the pid, a UTF-16 line in
   `DBWIN_BUFFER2`, an ANSI line in `DBWIN_BUFFER`, and the claim-and-announce order a real writer
   uses — and asserts a line arrives once, with the pid that wrote it, and that a second line can be
   written at all, which is the assertion that the token came back.

   What is still not demonstrated is `kernel32`'s half, and going after it found two bugs in this
   reader on the way, which is what the leg is now shaped for:

   * `DBWIN_REQUEST` had been made as an event. An event of that kind starts unsignalled, so every
     writer's very first wait failed inside its own timeout, `OutputDebugString` concluded there was
     no monitor in the session, and dropped the line — while all four names existed and appeared in a
     handle listing, which is why three attempts to catch a line here had looked like a session that
     does not log rather than like a monitor built wrong. It is a semaphore with initial count one,
     released by the reader after each line.
   * the namespace was not being chosen, only assumed. Measured on this machine, in order: none of
     the four names existed until something made them; a `OutputDebugStringW` call from a plain
     process created none of them; and with all four made by hand in the session namespace by a
     same-session monitor, a write from that same session still produced no signal on `DBWIN_READY`.
     `Global\DBWIN_BUFFER` cannot be ruled out as the reason and cannot be tested from here either,
     because creating a section in `Global\` needs `SeCreateGlobalPrivilege` — a non-elevated
     `CreateFileMappingW` there returns error 5, while the *semaphore* of the same name is accepted,
     which is exactly the split that makes DebugView ask for an elevated prompt to capture globally.

   So `trace` registers global-first and says which one it got. Both branches have now been sat in on
   this machine. Un-elevated it reports `this session's namespace only` and catches nothing; elevated it
   reports `the global namespace, which is every session's writers` — and caught nothing either, from a
   same-session writer, from a fresh process whose first act was the write, and with the filter off.
   Four shapes in all, tabulated under [How to see what a host asked for](#how-to-see-what-a-host-asked-for),
   which also records the one way in which elevation was worse than useless: a medium-IL process was
   refused `OpenSemaphoreW` on a High-IL monitor's `Global\DBWIN_REQUEST`, so an un-elevated writer
   cannot take the token from an elevated monitor and concludes that no monitor exists.
   `tests/debug.rs` continues to pass, which is what makes this a statement about `kernel32` on this
   build rather than about the protocol: the leg writes the writer's half by hand and the line arrives.

   Which is why every one of those sentences is now also appended to a file the user names, and read
   back by `nice-azo-ctl log`. The OBS argument no longer rests on a route nobody can hear: the DLL leg
   `what_a_host_asked_for_reaches_the_trace_file` points `NICE_AZO_TRACE` at a file, asks the built DLL
   for the four-buffer shape and the inputs-only one, and asserts both request lines
   and the `cut 2 input channels` line came out of the DLL's own write.

The DLL leg earned its keep twice. The first time was the `Prepared`-too-early bug above. The
second was found the moment `createBuffers` stopped refusing and the ignored test was allowed to
call `start`: **the clock never fired**. Its wait loop called `WaitForSingleObject` on the
timer, discarded the result, then asked a second time with a zero timeout and treated
`WAIT_TIMEOUT` as "this wake-up is not a tick". A waitable timer is reset by the wait that
returns, so the second question could only ever be answered `WAIT_TIMEOUT`, and `tick` was never
called. `start` answered `OK`, `getSamplePosition` sat at zero, and every test above the clock
passed, because everything above the clock only ever *asked* for a callback. The loop now reads
the first wait's return value, and `tests/clock.rs` counts real ticks in a window so the bug
cannot come back on a tidy-up.

The dogfood leg earned its keep on its first run, and with the kind of bug only a second
implementation finds. `install` had been writing `Description` as `Nice Azo (rack output bus)` —
a caption, on the theory that a driver list is a place where a sentence helps. It is not a
caption: it is the name a host reports the driver by, the string a settings file stores, and
`Wanted::second_device` is compared to it with `==`, with a deliberate refusal to guess when it
misses (`nice-common/src/devices.rs:523-537`). So the device was listed in the dropdown *and*
returned no rates, no buffers and no channels to every query for the name everyone uses: present
and unusable. Two of the three self-probe tests caught it and one did not, because it asked
`names.iter().any(|n| n.contains(DEVICE))` — satisfied by the parenthetical. Both `contains`
checks are gone, in that test and in `tests/register.rs`, for the reason just given. The same run
showed `InprocServer32` holding `\\?\C:\Users\…`, the verbatim prefix `canonicalize` produces,
while `install --print` had never emitted it: one key, two writers, two strings.

Not run:

* The Linux leg of the gate. Nothing above `win` is Windows-specific — `stream`, `bus`, `driver`,
  `sys` and `consume` are what they are, which is why `tests/stream.rs` runs on both legs — but no
  Linux target is installed here (`rustup target list --installed` answers
  `wasm32-unknown-unknown` and `x86_64-pc-windows-msvc`) and a cross-compile to a target that
  cannot run tells you less than it appears to.
* Anything that would show the samples rather than their count and their size. The rack's blocks
  arrive in the page, at rate, from the process that owns the stream, at a level `watch` now prints —
   and that is as far as it goes: no application has read the bus back through a host and nothing has
  compared a sample to what the rack sent, so "the device carries the rack's audio" is a statement
  about the level and the clock, which is all the evidence there is until milestone 2 puts a reader
  on the other end.

## Deliberate non-goals, for now

32-bit Windows (a second build and a `WOW6432Node` registration; OBS and Reaper are 64-bit);
macOS and Linux (ASIO on macOS is dead — there the same job is CoreAudio's aggregate device or
JACK, and this crate is `cfg(windows)` at the boundary); mixing two producers into one bus (the
second is refused in words, because ASIO gives a driver no way to say which host a block came
from); time code, input monitoring, SPI; any control panel inside a host's process.

ASIO is a trademark of Steinberg Media Technologies GmbH. This crate declares the interface
instead of licensing it, the same way `azo` and cwASIO do, and ships no Steinberg material.
