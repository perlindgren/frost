//! The ASIO driver interface, declared from the driver's side.
//!
//! ASIO has no import library and no stable C ABI: the interface is a C++ vtable
//! whose slots a host reaches through a COM-style pointer, and Steinberg ships it as
//! headers under a proprietary licence. This repository has kept those headers out of
//! the tree since `nice-common`'s asio transport replaced the cpal transport, and a driver
//! has no more reason to want them than a host did: every type below is a layout and
//! a calling convention, written out here in project-owned code.
//!
//! Two independent declarations agree with this one, which is the evidence it rests
//! on:
//!
//! * `azo-sys` 0.4.1 — the host this repository already drives Windows audio with —
//!   declares the same 21 methods in the same order (`azo-sys-0.4.1/src/lib.rs:25-48`),
//!   because that order *is* the vtable, and it is wrong nowhere in the field.
//! * `cwASIO` (MIT), a clean-room reimplementation of the same API, fills a vtable of
//!   3 + 21 function pointers in the order given here
//!   (`src/cwASIOdriver_skeleton.c`, `myAsioDriverVtbl`).
//!
//! The layouts mirror `azo-sys` exactly, including the two `packed(4)` structures
//! ([`Callbacks`] and [`BufferInfo`]): the host that hands us a `BufferInfo` was
//! compiled against that layout, so a mismatch is a wrong `channel_num` read, not a
//! compile error. `tests/abi.rs` asserts the sizes and offsets.
//!
//! The one ABI question this file does not answer is whether ASIO 2.3's
//! system-preference interface adds slots to this vtable or is reached some other way.
//! Both sources above stop at 21 methods, so this declaration does too; it is the
//! first thing to check against a host built against 2.3, and `README.md` carries it as
//! an open question rather than a footnote here.

use std::ffi::{c_long, c_void};

/// `ASIOBool`. `TRUE` is 1 and a host tests truthiness, not equality. Derived `Default` is
/// `FALSE`, which is the right guess for the one method that answers this type: a driver that
/// cannot tell is a driver that did not open the host's window.
#[repr(transparent)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Bool(pub c_long);

impl Bool {
    pub const FALSE: Self = Self(0);
    pub const TRUE: Self = Self(1);
}

impl From<bool> for Bool {
    fn from(value: bool) -> Self {
        Self(value as c_long)
    }
}

/// `ASIOError`. The values are the ones `azo-sys` names (`azo-sys-0.4.1/src/lib.rs`),
/// which match the SDK's; `SUCCESS` is the 2.x code that a `future()` answer uses to
/// distinguish itself from `OK`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultCode(pub c_long);

// Not derived. A derived `Default` for a tuple struct is `Self(0)`, which here is `OK`: every
// "no answer" in this driver would become a promise, in the one situation — a panic on the way
// out of a vtable slot — where a promise is the worst thing to give a host that is about to
// allocate buffers against it.
impl Default for ResultCode {
    fn default() -> Self {
        Self::NOT_PRESENT
    }
}

impl ResultCode {
    pub const OK: Self = Self(0);
    pub const SUCCESS: Self = Self(0x3f48_47a0);
    /// The device, or the thing asked about, is not there.
    pub const NOT_PRESENT: Self = Self(-1000);
    pub const HW_MALFUNCTION: Self = Self(-999);
    pub const INVALID_PARAMETER: Self = Self(-998);
    pub const INVALID_MODE: Self = Self(-997);
    pub const SP_NOT_ADVANCING: Self = Self(-996);
    pub const NO_CLOCK: Self = Self(-995);
    pub const NO_MEMORY: Self = Self(-994);
}

/// `ASIOSamples` and `ASIOTimeStamp`: a 64-bit count carried as two 32-bit words,
/// high word first — the same split `azo-sys`'s `I64Split` makes, and the reason this
/// is a struct and not an `i64`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Split64 {
    pub hi: u32,
    pub lo: u32,
}

impl Split64 {
    pub const fn new(value: u64) -> Self {
        Self {
            hi: (value >> 32) as u32,
            lo: value as u32,
        }
    }

    pub const fn get(self) -> u64 {
        ((self.hi as u64) << 32) | self.lo as u64
    }
}

/// `ASIOSampleType`, of which this device knows one: `19`, 32-bit float, least
/// significant byte first — the format every `nice-*` plugin works in, so a pass
/// through this bus converts nothing.
pub type SampleType = c_long;
pub const SAMPLE_TYPE_F32_LSB: SampleType = 19;

/// `kAsioSelectorSupported` &c. — the driver's questions to the host through
/// [`Callbacks::asio_message`].
pub mod message {
    use super::c_long;
    pub const SELECTOR_SUPPORTED: c_long = 1;
    pub const ENGINE_VERSION: c_long = 2;
    pub const RESET_REQUEST: c_long = 3;
    pub const BUFFER_SIZE_CHANGE: c_long = 4;
    pub const RESYNC_REQUEST: c_long = 5;
    pub const LATENCIES_CHANGED: c_long = 6;
    pub const SUPPORTS_TIME_INFO: c_long = 7;
    pub const SUPPORTS_TIME_CODE: c_long = 8;
    pub const OVERLOAD: c_long = 15;
}

/// The host-to-driver selectors of [`crate::sys::DriverVtbl::future`].
pub mod future {
    use super::c_long;
    pub const ENABLE_TIME_CODE_READ: c_long = 1;
    pub const DISABLE_TIME_CODE_READ: c_long = 2;
    pub const SET_INPUT_MONITOR: c_long = 3;
    pub const CAN_INPUT_MONITOR: c_long = 9;
    pub const CAN_TIME_INFO: c_long = 10;
    pub const CAN_TIME_CODE: c_long = 11;
    /// ASIO 2.2 overload reporting. Answered `ResultCode::OK` only by an instance that
    /// really counts drop-outs; see `driver::Driver::overload_supported`.
    pub const CAN_REPORT_OVERLOAD: c_long = 0x2404_2012;
    pub const GET_INTERNAL_BUFFER_SAMPLES: c_long = 0x2504_2012;
}

/// `ASIOTime`/`ASIOTimeInfo`: only the shape is declared. This device has no time code
/// and says so in `future(CAN_TIME_CODE)`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Time {
    pub reserved: [c_long; 4],
    pub time_info: [c_long; 8],
    pub time_code: [c_long; 8],
}

/// `ASIOCallbacks`. Four bare function pointers with no user-data field, which is why
/// a host that opens two streams needs two distinct `Callbacks` objects: the address
/// is the only thing that says which stream a callback belongs to. `nice-common`
/// discovered this from the host side (`asio_io.rs:57-66`); a driver sees the same
/// thing from the other end.
#[repr(C, packed(4))]
#[derive(Debug, Clone, Copy)]
pub struct Callbacks {
    /// "The block at `index` is live": the host fills its outputs and reads its
    /// inputs. This device is the one that calls it, in both roles, because in both
    /// roles the clock is ours.
    pub buffer_switch: unsafe extern "system" fn(index: c_long, direct_process: Bool),
    /// Sent after a rate the *driver* chose has taken effect. This device never
    /// changes the rate under a host, so it never sends this.
    pub sample_rate_did_change: unsafe extern "system" fn(sample_rate: f64),
    pub asio_message: unsafe extern "system" fn(
        selector: c_long,
        value: c_long,
        message: *const c_void,
        opt: *const f64,
    ) -> c_long,
    /// The timed form of `buffer_switch`, returning the driver's own timing. Sent
    /// only to a host that answered `SELECTOR_SUPPORTED(SUPPORTS_TIME_INFO)` with
    /// true, which this device asks before it considers using.
    pub buffer_switch_time_info: unsafe extern "system" fn(
        params: *mut Time,
        index: c_long,
        direct_process: Bool,
    ) -> *mut Time,
}

/// `ASIOChannelInfo`. The host fills `channel`, `is_input` and `channel_group`; the
/// driver answers `is_active`, `type` and `name`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ChannelInfo {
    pub channel: c_long,
    pub is_input: Bool,
    pub is_active: Bool,
    pub channel_group: c_long,
    pub sample_type: SampleType,
    pub name: [u8; 32],
}

/// `ASIOBufferInfo`. `buffers` comes in null and goes out as the driver's two halves,
/// each one `buffer_size` frames of `sample_type`. `packed(4)` because that is how
/// `azo-sys` declares it and how the hosts of this tree were built.
#[repr(C, packed(4))]
#[derive(Debug, Default, Clone, Copy)]
pub struct BufferInfo {
    pub is_input: Bool,
    pub channel_num: c_long,
    pub buffers: [*mut c_void; 2],
}

/// `ASIOClockSource`. One entry, `Internal`, is the whole of this device's clock story
/// as far as a host is concerned: the real clock is the producer's device and the
/// consumer's timer, and neither is a word a host can act on.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ClockSource {
    pub index: c_long,
    pub associated_channel: c_long,
    pub associated_group: c_long,
    pub is_current: Bool,
    pub name: [u8; 32],
}

/// The vtable a host walks. `IUnknown`'s three, then the 21 ASIO methods in
/// declaration order, then a null tail (see the module note).
///
/// Every slot is `unsafe extern "system"` and takes this pointer first; a C++
/// `this` is exactly that.
#[repr(C)]
pub struct DriverVtbl {
    pub query_interface: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult,
    pub add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub init: unsafe extern "system" fn(this: *mut c_void, sys_ref: *mut c_void) -> Bool,
    pub get_driver_name: unsafe extern "system" fn(this: *mut c_void, name: *mut u8),
    pub get_driver_version: unsafe extern "system" fn(this: *mut c_void) -> c_long,
    pub get_error_message: unsafe extern "system" fn(this: *mut c_void, string: *mut u8),
    pub start: unsafe extern "system" fn(this: *mut c_void) -> ResultCode,
    pub stop: unsafe extern "system" fn(this: *mut c_void) -> ResultCode,
    pub get_channels: unsafe extern "system" fn(
        this: *mut c_void,
        inputs: *mut c_long,
        outputs: *mut c_long,
    ) -> ResultCode,
    pub get_latencies: unsafe extern "system" fn(
        this: *mut c_void,
        in_latency: *mut c_long,
        out_latency: *mut c_long,
    ) -> ResultCode,
    pub get_buffer_size: unsafe extern "system" fn(
        this: *mut c_void,
        min: *mut c_long,
        max: *mut c_long,
        preferred: *mut c_long,
        granularity: *mut c_long,
    ) -> ResultCode,
    pub can_sample_rate:
        unsafe extern "system" fn(this: *mut c_void, sample_rate: f64) -> ResultCode,
    pub get_sample_rate:
        unsafe extern "system" fn(this: *mut c_void, sample_rate: *mut f64) -> ResultCode,
    pub set_sample_rate:
        unsafe extern "system" fn(this: *mut c_void, sample_rate: f64) -> ResultCode,
    pub get_clock_sources: unsafe extern "system" fn(
        this: *mut c_void,
        clocks: *mut ClockSource,
        count: *mut c_long,
    ) -> ResultCode,
    pub set_clock_source:
        unsafe extern "system" fn(this: *mut c_void, reference: c_long) -> ResultCode,
    pub get_sample_position: unsafe extern "system" fn(
        this: *mut c_void,
        samples: *mut Split64,
        stamp: *mut Split64,
    ) -> ResultCode,
    pub get_channel_info:
        unsafe extern "system" fn(this: *mut c_void, info: *mut ChannelInfo) -> ResultCode,
    pub create_buffers: unsafe extern "system" fn(
        this: *mut c_void,
        infos: *mut BufferInfo,
        channels: c_long,
        buffer_size: c_long,
        callbacks: *mut Callbacks,
    ) -> ResultCode,
    pub dispose_buffers: unsafe extern "system" fn(this: *mut c_void) -> ResultCode,
    pub control_panel: unsafe extern "system" fn(this: *mut c_void) -> ResultCode,
    pub future: unsafe extern "system" fn(
        this: *mut c_void,
        selector: c_long,
        opt: *mut c_void,
    ) -> ResultCode,
    pub output_ready: unsafe extern "system" fn(this: *mut c_void) -> ResultCode,
}

/// Every method slot: `IUnknown`'s three plus ASIO's 21. Asserted against
/// `size_of::<DriverVtbl>()` in `tests/abi.rs`, so a method added to the declaration
/// without its function, or one dropped, fails a test instead of leaving a host to
/// call the neighbour of the function it meant.
pub const VTABLE_SLOTS: usize = 3 + 21;

/// `IUnknown`'s IID. Written out rather than imported: this crate must not need a COM
/// metadata story to say what its three first slots answer to.
pub const IID_IUNKNOWN: Guid = Guid::from_u128(0x0000_0000_0000_0000_c000_0000_0000_0046);

/// The CLSID this driver registers under, and — because ASIO reuses it as the
/// interface id — the `riid` a host asks `query_interface` for. `azo` does exactly
/// that (`azo-0.6.1/src/driver.rs:222-226`), as does cwASIO's skeleton.
/// Grouped the way a GUID is written — 8-4-4-4-12 — rather than in even nibbles, because the
/// boundaries in that number are what a reader is comparing against the value in the registry.
#[allow(
    clippy::unusual_byte_groupings,
    reason = "GUID grouping, not arithmetic"
)]
pub const CLSID_NICE_AZO: Guid = Guid::from_u128(0x7a5c_1e30_9e4b_4b77_8f3a_2d6c5a1b9c44);

/// `IClassFactory`'s IID, for the `riid` a host asks `DllGetClassObject` for.
pub const IID_ICLASS_FACTORY: Guid = Guid::from_u128(0x0000_0001_0000_0000_c000_0000_0000_0046);

/// `GUID`/`IID`: 16 bytes, the first three fields little-endian on Windows. Same
/// layout `windows::core::GUID` has; declared here so `sys` stays usable from a test
/// on any host.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn from_u128(v: u128) -> Self {
        Self {
            data1: (v >> 96) as u32,
            data2: (v >> 80) as u16,
            data3: (v >> 64) as u16,
            data4: [
                (v >> 56) as u8,
                (v >> 48) as u8,
                (v >> 40) as u8,
                (v >> 32) as u8,
                (v >> 24) as u8,
                (v >> 16) as u8,
                (v >> 8) as u8,
                v as u8,
            ],
        }
    }

    /// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`, upper case, the spelling
    /// `reg.exe` and the registry convention show.
    pub fn to_reg_string(self) -> String {
        let d = self.data4;
        format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

/// `HRESULT`. Only the two values this driver returns by name; the `windows` crate's
/// type is `#[repr(transparent)]` over the same `i32`, so the export boundary can use
/// either.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HResult(pub i32);

impl HResult {
    pub const OK: Self = Self(0);
    pub const NO_INTERFACE: Self = Self(0x8000_4002u32 as i32);
    pub const CLASS_NOT_REGISTERED: Self = Self(0x8004_0154u32 as i32);
    pub const INVALIDARG: Self = Self(0x8007_0057u32 as i32);
    pub const OUT_OF_MEMORY: Self = Self(0x8007_000eu32 as i32);
    pub const NOT_IMPLEMENTED: Self = Self(0x8000_4001u32 as i32);
    /// `S_FALSE`: success, with the answer no. Only `DllCanUnloadNow` needs it, and a caller
    /// that tests for zero alone reads it as a refusal — which, for "may I unload this DLL",
    /// happens to be the conclusion it should reach.
    pub const S_FALSE: Self = Self(1);
}

/// How many channels the device offers in each direction: one stereo pair in, one
/// stereo pair out. Fixed, because the bus carries one stereo pair and ASIO has no way
/// to say "channels appear when a producer does" — `get_channels` is asked before
/// `init` has seen anything.
pub const CHANNELS_PER_SIDE: c_long = 2;
