//! The numbers the device commits to, in one file, because they are all things a host
//! caches at open and a user reads in a panel.

use std::ffi::c_long;

/// The name a host shows, and the name the registration key carries. `getDriverName`
/// holds 31 characters plus a NUL, and hosts also build a label out of the registry key
/// name — the two are kept identical so a user comparing a device list with
/// `regedit.exe` is not comparing two names.
pub const DRIVER_NAME: &str = "Nice Azo";

/// `getDriverVersion`. The device's own version, not ASIO's: 1.0 as `100`.
pub const DRIVER_VERSION: c_long = 100;

/// The rates, in Hz. Three because those are the three every `nice-*` standalone and the
/// rack's own ASIO devices offer between them, and a virtual device that offers a rate no
/// hardware on the machine can reach invites a settings file that will not open.
pub const RATES: [u32; 3] = [44_100, 48_000, 96_000];

/// The rate a host gets if it asks for none: the one the rack's second driver is copied
/// at most often, and the safest default for an OBS that has no opinion.
pub const DEFAULT_RATE: u32 = 48_000;

/// The buffer ladder, as `getBufferSize` answers it: 32 to 256 frames, every integer in
/// between (`granularity == 1`), preferring 64.
///
/// A ladder of exactly 32/48/64/96/128/192/256 is not expressible — ASIO's granularity
/// is one step, and that set is neither arithmetic nor `min * 2^n`. Rather than refuse
/// six of the seven, the device takes any size in the range, which is what it actually
/// does: the bus is block-size agnostic and the copy in the rack is resampled anyway. A
/// host that wants 512 is refused by `MAX_FRAMES`, which is the one consequence of the
/// ceiling worth stating: a host with no setting below 512 will not open this device.
/// `MAX_FRAMES` is where that changes, and nothing else does.
pub const MIN_FRAMES: u32 = 32;
pub const MAX_FRAMES: u32 = 256;
pub const PREFERRED_FRAMES: u32 = 64;
/// "Every size between [`MIN_FRAMES`] and [`MAX_FRAMES`]", in ASIO's units.
pub const GRANULARITY: c_long = 1;

/// The sizes a panel offers and the tests walk. Not what the driver answers — that is the
/// ladder above — but the seven a human is shown, and the seven CI proves.
pub const CHOICES: [u32; 7] = [32, 48, 64, 96, 128, 192, 256];

/// Extra blocks a block spends crossing the device, in each direction: one written by a
/// host into a half-buffer, one in the bus, one read out of it into a half-buffer.
/// Reported through `getLatencies` rather than discovered by a user measuring a snare.
pub const BRIDGE_BLOCKS: u32 = 2;

/// Frames of latency a host is told about beyond the block it was given. Two blocks
/// covers [`BRIDGE_BLOCKS`] at any size in the ladder; a host that adds its own buffering
/// adds it to the total, which is why this is a number of blocks and not of milliseconds.
pub const fn latency_frames(frames: u32) -> u32 {
    frames.saturating_mul(BRIDGE_BLOCKS)
}

/// Whether a rate is one this device claims. ASIO's rates are `double`s and hosts do pass
/// 44100.000001 after a round trip through a settings file, so the comparison is to
/// within a hundredth of a hertz.
pub fn rate_supported(rate: f64) -> bool {
    RATES.iter().any(|hz| (rate - *hz as f64).abs() < 0.01)
}

/// Whether a size is on the ladder. Checked by the driver before it allocates halves and
/// before it promises anything to a host.
pub fn size_supported(frames: u32) -> bool {
    (MIN_FRAMES..=MAX_FRAMES).contains(&frames)
}

/// The name of the shared file-mapping section, without a `Global\` prefix on purpose:
/// creating one of those needs `SeCreateGlobalPrivilege`, which would make the rack fail
/// to start when it was not elevated-as-admin for some other reason. Session-local is
/// also the right scope — two users on one machine are not listening to each other's
/// rack, and a second session gets its own silent device instead of a surprise.
#[cfg(windows)]
pub const SECTION_NAME: &str = "Local\\NiceAzo.Bus.1";

/// The registry key a host enumerates: `HKLM\SOFTWARE\ASIO\` + this. cwASIO documents the
/// two values under it (`CLSID`, `Description`), and so does this repository's own host,
/// which reads them case-insensitively as `clsid` and `description`
/// (`azo-0.6.1/src/driver.rs:138-150`).
pub const REG_ASIO_KEY: &str = r"SOFTWARE\ASIO";

/// Where the DLL path goes for `CoCreateInstance` to find it.
pub const REG_CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID";
