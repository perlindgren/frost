# Pairing differently named macOS devices onto one clock

Not implemented; analysis only. Written 2026-12-07, on the day the graphed
transport landed (`109fb98`), because the first limitation that transport
inherits is visible on every laptop in the world: **the rack's graph road opens
only when the input and output settings name the same device**, and a MacBook
presents its microphone and its speakers as two devices that can never be made
to share a name. The mic and the speakers hang off one audio engine and one
clock, so the laptop is paying the worker road's whole cushion — rings, the
monitor's drift correction, a thread of ordinary priority parked between polls,
some 5–7 ms of latency — to protect against drift between two streams that
physically cannot drift. The same argument covers the internal mic with
headphones on the jack, and any interface whose driver splits itself into
separate in/out device entries.

This document works out what a correct widening of the rule would be on
macOS, what it must refuse, what has to be measured before trusting a live
chain to it, and why none of it ships today.

## The rule as it stands, and exactly what it gives up

`graph_eligible` asks three questions: one device name on both sides, one
sample rate, one buffer size. Same-name is doing quiet heroics: when CoreAudio
hands you one device ID for both directions, one clock carries both streams
*by construction of the API* — there is nothing to verify, and the graph road
has no premise beyond it. Different names fall to the worker road regardless
of what the hardware is actually doing, and that is the conservative half of
the design: it is wrong about latency in cases like the laptop, and it can
never be wrong about *correctness*, because it never infers anything.

The worker road's absorption is what the graph road spends, so the size of
what is given up is the cushion itself. At the laptop's realistic block sizes
(the built-in I/O cannot negotiate the 32-frame blocks an interface takes —
CoreAudio's built-in latency is hundreds of microseconds before anything we do
with buffers) the loss is roughly the ring depth: input and output handoffs
hold a block or two, the monitor adds its reconstruction allowance, and the
worker's poll spacing sits on top. Call it a handful of milliseconds of
round-trip and one thread's worth of wakeups — invisible on a mixing rack,
exactly what a player standing at a laptop with a guitar through an amp
simulator feels.

The deeper problem is that the rule is not merely leaving performance on the
table, it is making a *false safety claim*: it implies different names might
mean different clocks, when for a large class of macOS device pairs the HAL
knows they are one. A widening is only worth doing if it can *prove* sameness
from the system rather than hope; everything below is about what proof looks
like.

## What CoreAudio actually knows

Three facts, from the framework's own properties — all three constants are
already in the dependency tree, as `objc2-core-audio` bindings under
`coreaudio-rs 0.14`, which cpal pulls in on Apple targets. No new dependency,
just direct property queries beside the ones cpal already makes.

**`kAudioDevicePropertyClockDomain`** (`'dklc'`, selector `0x636c6b64`). Read on
a device object, it returns an `AudioDeviceID`-typed identifier of the clock
domain the device belongs to. Apple's documented semantics are exactly the
predicate we want: **devices in the same clock domain are sample-accurate
synchronised** — not "close", not "locked by software", sample-accurate, the
HAL's own guarantee. The reported value is the ID of the device that is the
domain's clock master, which has a useful side effect: a device reporting
*itself* as its domain is a clock master, and two devices agreeing on any
third member of a domain are still one domain. This is the predicate the
widening is built on.

**`kAudioDevicePropertyDeviceUID`** (`' uid '`) returns the driver's stable
string for the device — `"AppleHDAEngineInput:1B,0,1,0:1"` for a built-in
microphone, `"AppleHDAEngineOutput:1B,0,1,1:0"` for the speakers. The digits
before the final colon are an IOKit service address: bus 0x1B, device 0,
function 1, both. So the built-in mic and speakers are the same silicon at the
same address, in two driver personalities. This is *corroborating* evidence —
a shared service root strongly suggests a shared engine — but it is string
parsing over a driver-chosen format, and drivers invent formats. It is a check
to keep, not a proof to rely on.

**`kAudioDevicePropertyClockIsStable`**, read before anything else, answers
whether the clock is a lie *right now*: a device re-locking after losing sync
reports unstable, and a domain match decided during a re-lock is a match that
is about to become interesting. Also relevant: `kAudioDevicePropertyTransportType`
(BuiltIn, USB, FireWire, PCI, and — the one that matters here — the virtual
and aggregate families), and `kAudioDevicePropertyClockSource`/`kAudioDevicePropertyDataSource`,
which say whether the device is slaved to something external.

There is one more entry point worth naming: the *aggregate device*. The
OS-supported way to combine the mic and the speakers is an aggregate device,
which CoreAudio itself clocks with sample-rate conversion between members —
the HAL performing resampling between two streams is the HAL asserting they
are *not* one clock. Whether an aggregate reports its members' domains or its
own synthetic one is an open measurement question (see below), but the rule
can be written so the question never has to be answered: if the user chose an
aggregate, they chose its guarantees already, same-name applies, and the
pairing predicate never fires for aggregates.

## The predicate, written honestly

The widened eligibility test, in full:

```text
graph_eligible(in, out):
    rates equal  &&  buffer sizes equal
    && (
        in.name == out.name                       // today's rule, unchanged,
                                                  // no query needed
        || (target is macOS
            && domain(in) is Some(d)              // the property answered
            && domain(out) is Some(e)             // at all
            && d == e                             // one domain
            && d != 0                             // 0/none is not a domain
            && transport(in) and transport(out) are hardware transports
                                                  // BuiltIn, USB, FireWire,
                                                  // PCI — never virtual,
                                                  // never aggregate
            && clock_is_stable(in) && clock_is_stable(out))
    )
```

Every failure of the second arm falls back to the worker road in silence:
eligibility is a property of the machine, not a user choice, and a refused
pairing should look exactly like yesterday, not like an error. The order of
the conjunctions is deliberate — the same-name case never issues a property
query, so the cost of the widening on the path that already worked is zero.

Two shape changes come with it, which is most of why this is a design rather
than a patch. `graph_eligible` is currently a free function comparing settings
strings; the predicate needs CoreAudio object IDs, which exist only on the
open thread where cpal's `Device` handles live. So the backend supplies the
test: cpal-on-macOS closes over the two devices it just matched, cpal
elsewhere and the non-ASIO Windows path keep name equality, the custom ASIO
transport keeps its single-device assumption (its UI picks one card anyway),
JACK stays unconditional — a client is born on the server's clock. That
plugs neatly into the seam `open_graphed` already has: settings decide *what
to open*, the backend decides *whether one clock carries it*.

Getting the `AudioDeviceID` out of cpal is the only plumbing risk. cpal's
macOS `DeviceId` wraps `(AudioUnitElement, AudioDeviceID)`; if
`Device::id()`'s type is downcastable in the version we vendor, the query is
two `AudioObjectGetPropertyData` calls written against the same
`coreaudio-sys`/`objc2-core-audio` symbols cpal links. If it is not, the
alternative — enumerating HAL devices and matching cpal's device against
them by UID — is more code for the same answer. Either way this is contained
inside the macOS cfg.

The domain property also has an unresolved scope question: the SDK exposes it
per-scope rather than global, so the query is "input scope of the input
device's domain vs output scope of the output device's domain", with a global
read as a fallback. Which read is authoritative is a first-measurement item,
not a guess to ship on.

## What the domain promise does *not* cover

The graph road's premise is stronger than "the samples are on one clock", and
it is worth stating the gap the domain property leaves open, because `gaps` is
the instrument that will find it if it opens:

- **Same clock is not same thread.** The transport's tight form assumes the
  capture leg and the render leg of a cycle are ordered tightly enough that
  capture's frames are in hand when render asks for them. For one device ID
  that holds — the HAL runs one IOProc per engine, and cpal's separate input
  and output builders on the same device attach to the same engine thread. For
  *two device IDs sharing a domain* it is an inference: one engine, so one
  interrupt, so one thread; but two I/O Procs on one engine, running in which
  order, is not something the domain property promises. If the render cycle
  routinely runs before the capture cycle of the same tick, `gaps` will show
  the small steady climb that is this document's failure condition — and the
  fix would be a one-block delay on the graph road, converting the ordering
  question into two blocks of latency, which may or may not beat the worker
  road depending on the sizes involved. This ordering must be *measured* on
  the hardware before the predicate is allowed to go live.
- **A domain can be reconfigured under us.** A clock-source change, a
  data-source change, the domain master itself being ejected — any of these
  can dissolve the premise between eligibility and catastrophe. The worker
  road shrugs these off because it never assumed. The widening needs
  `kAudioDevicePropertyClockDomain`'s property-listener addressed on *both*
  devices: a domain change is an in-flight premise loss, and the correct
  response is the same silent reopen the rack already runs on device death,
  landing on whichever road the new reality supports. Without the listener,
  a mid-set premise loss is exactly the class of bug this document's rule
  exists to prevent.
- **Drivers lie about properties in ways drivers do.** The 0-means-unknown
  rule and the transport-type whitelist cover the known lies (virtual devices
  reporting themselves as domains; some drivers reporting a domain only on one
  scope). The whitelist is why a BlackHole or a DMA pairing stays on the
  worker road even if it answers the domain query with matching nonzero
  garbage.

## The measurements, before any of this is allowed near a live chain

All of it is enumerable from one small debug tool — an `xtask` subcommand or a
temporary printout in settings enumeration — and all of it must be run on the
M4, the interface box, and eventually a stock Intel Mac:

1. Enumerate every visible device with its clock domain per scope, transport
   type, UID and clock-stable flag. The built-in mic and speakers *should*
   share a domain reporting the codec; confirm, and note what the phones jack
   reports on the same codec — same domain as the speakers, or a third value.
2. Two USB interfaces that share a physical hub or daisy-chain (if any exist
   on the bench): confirm they report *different* domains unless they are
   genuinely word-clock locked, and that word-clock-locked pairs report the
   same one. The rule's refusals must be as real as its acceptances.
3. A user-made aggregate of the mic and the speakers: record what it reports,
   even though the rule refuses aggregates anyway — a datum now is cheaper
   than a support story later.
4. The ordering question, on whatever pair the measurements say is same-
   domain: open the graph road with the two names and watch `gaps`. Zero over
   a long session with a loopback cable is the acceptance test; a steady
   climb means the one-block-delay redesign, as above.

## Why it waits

Three reasons, in order of weight. The predicate above is correct as read,
but correctness of a *policy* is not the same as correctness of the *facts* it
reads — the domain semantics need the measurements, and one of them (the
same-engine thread ordering) is a genuine design question with a latency cost
hanging on the answer. Second, the whole graph road is hours old at the time
of writing: its premise has never run on real audio for an evening, and
widening who may use it before the first dogfood session has told us what
`gaps` and the counters do on the machine they run on would be instrumenting
a guess with another guess. Third, the beneficiary is the highest-latency
hardware in the house — built-in I/O is the pair that *least* needs the
last few ms, in the configuration where a few ms matter least. The rule to
live by for now is exactly what shipped: interface in and out under one name
takes the graph road; a laptop plays it the way it played it yesterday. When
the measurements exist, the predicate is maybe a day including the listener,
and the instrument to prove it — four counters with names, now on the
master's tooltip — is already built.
