//! A virtual Azo device: whatever the rack is playing, as a stereo input for every
//! other ASIO host on the machine.
//!
//! # Three nouns
//!
//! **ASIO** is the interface — Steinberg's, declared in [`sys`] rather than licensed.
//! **`azo`** and **`azo-sys`** are the Rust crates that implement a *host* for that
//! interface, which is what `nice-common`'s asio transport is built on: it is how the rack
//! opens any second driver, this one included. **Azo** is this device: "Nice Azo",
//! `niceazo.dll`, `Local\NiceAzo.Bus.1`, `nice-azo-ctl`. Azo speaks an ASIO-compatible
//! interface and is not itself ASIO — no SDK, no C++, no licence. The one thing it adds to
//! the interface is that several driver objects live in one process, which the COM layer
//! never promised by itself: `azo-sys` records that `IASIO` has no IID at all and that each
//! driver's interface is a private redeclaration using the implementation's own CLSID as its
//! IID (`azo-sys-0.4.1/src/lib.rs:15-17`), so keeping two of them apart is the host's work,
//! which `nice-common` does with one state slot and one callback set per driver. Keeping the
//! three words apart is not ceremony: the device appears in a host's dropdown because it
//! presents as an ASIO driver, and the rack's second-output setting accepts any ASIO driver,
//! so both words are correct in their own place and wrong in the other's.
//!
//! # What this is for
//!
//! `nice-rack` already runs its plugins into one ASIO device. A second device on the
//! same machine — one that no audio cable is attached to — lets a third-party host take
//! that same stereo pair: OBS records it, a DAW prints it, a phone call carries it. The
//! rack opens this device the way it opens any second ASIO output (`Wanted::second_device`
//! in `nice-common`'s asio transport) and writes into it through the copy its `Copier`
//! already maintains; the other host reads it through this crate's input channels. Nothing
//! here knows what the rack is doing to the audio, which is the point: the rack could be
//! running one gate or nothing at all.
//!
//! # What a driver actually is
//!
//! An ASIO driver is an in-process COM server — a DLL that `CoCreateInstance` builds
//! *inside* the application that selected it (`azo-0.6.1/src/driver.rs:222`). That one
//! fact decides the whole design:
//!
//! * The DLL runs in somebody else's process, at their bitness, for as long as they keep
//!   it open. It must not need anything installed beyond its own registration: no
//!   `crt` DLL (`.cargo/config.toml` gives this workspace a static one), no runtime
//!   download, nothing on `PATH`.
//! * It cannot own the machine's real audio device. In the rack's process that device is
//!   already held by the rack's *first* ASIO driver; in OBS's process there is no owner
//!   at all. So this device owns nothing but a page of shared memory, and the samples
//!   that page carries ([`bus`]).
//! * A host calls `bufferSwitch` only when *we* call it. There is no hardware interrupt
//!   behind a virtual device, so every instance has a clock of its own ([`win::clock`]),
//!   and the gap between two clocks is closed by resampling rather than by waiting — the
//!   same conclusion `nice-common` reached for its own second driver.
//!
//! # Layout of the crate
//!
//! [`sys`] declares the interface a host walks; [`driver`] is one instance's state
//! machine; [`stream`] is the audio path a running instance owns on its own thread;
//! [`bus`] is the shared-memory fan-out; [`consume`] turns a bus at one clock into blocks
//! at another; [`win`] is the only Windows-specific code — the COM object, the class
//! factory, the exports, the clock, the mapping, the registration. Everything above `win`
//! compiles and is tested on any host, so the Linux leg of the gate exercises the protocol
//! that only ever carries audio on Windows.
//!
//! The rack side is in `nice-common::asio_io`: `Wanted::second_device` names this device
//! and `Copier` feeds it from the output block, at this device's own clock.

// The workspace's convention: a crate denies unsafe and the modules that must have it
// say so at their own door, with the reason (`nice-common/src/asio_io.rs:88-93` is the
// precedent). Here that is `bus`, which reads a page another process wrote, and `win`,
// which answers a vtable a host built.
#![deny(unsafe_code)]
#![allow(
    clippy::missing_safety_doc,
    reason = "the unsafe fns here are vtable slots"
)]
// LNK4104, from the linker: "export of symbol `DllGetClassObject` should be PRIVATE". That
// advice is for DLLs that must not advertise an entry point; an in-process COM server is the
// opposite case, because `CoCreateInstance` finds the DLL by asking for that export by name and
// `regsvr32` for the other two. A cdylib's export list is generated from its `#[no_mangle]`
// items, so PRIVATE is not a setting this crate has; suppressing the advice is the only lever,
// and dropping the exports to silence it would leave a DLL that registers and then cannot be
// created. Scoped to this crate because it is the only one here that is a DLL.
#![allow(
    linker_messages,
    reason = "LNK4104 on the four DLL entry points, which a COM server must export"
)]

pub mod bus;
pub mod config;
pub mod consume;
pub mod driver;
pub mod log;
pub mod settings;
pub mod stream;
pub mod sys;

#[cfg(windows)]
pub mod win;
