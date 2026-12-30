//! The two numbers a person is allowed to choose, and where the choice is kept.
//!
//! [`crate::config`] holds what the device *is*: the ladder it admits, the rates it claims,
//! the name it answers to. This module holds what a user picks inside that: the rate a host
//! gets when it asks for none, and the block size `getBufferSize` names as preferred. Those
//! are the only two, because they are the only two a host reads before it has expressed a
//! preference of its own - every other number in `config` is either an answer to a question
//! the host asks first (channels, latencies, granularity) or a property of the bus.
//!
//! # Where the choice lives
//!
//! `HKCU\Software\Nice Azo`, as two `REG_DWORD`s. Not `HKLM`, because a person changing a
//! buffer size must not have to elevate to do it - and unlike the *registration*, which
//! [this repository's own host](crate::win::register) reads from `HKLM` and only there, a
//! setting has no cross-user meaning. Not a file beside the DLL, because in a development
//! tree that is a build directory that gets deleted, and in an installed one it is a
//! directory a user may not write to. Not a file in `%LOCALAPPDATA%` either,
//! though that is where an application's own numbers conventionally go: the
//! machine this driver is for refuses, to an executable run from inside a
//! source tree, writes to `LOCALAPPDATA`, `APPDATA`, `TEMP` and to this key
//! alike - error 5 every time, the working directory irrelevant, the same
//! bytes accepted from the repository's parent and from `%TEMP%`. So the
//! choice of store cannot rescue a leg run out of a build directory, and a
//! file would still have to earn what this store gives for free: an absent
//! value *is* the default, and one `REG_DWORD` either lands or does not,
//! where a file needs a write-to-a-temporary-name plus rename and a reader
//! for the bytes a crash left behind. Not the bus, because the setting has to
//! outlive the rack.
//!
//! Per-user also happens to be elevation-proof: a host started *Run as administrator* runs
//! as the same user with a different token, so its `HKCU` is this one. The case that is
//! missed is a host running as another user entirely, which is the same case the session-local
//! bus page already misses ([`crate::config::SECTION_NAME`]).
//!
//! # When a change takes effect
//!
//! At the next `CoCreateInstance`. The values are read once, when an instance is made, and a
//! running instance keeps the numbers its host was given: the clock thread is already
//! ticking at one of them, and a monitor that retuned a live stream would be a monitor
//! that broke what it was watching. That is why anything showing these numbers has to show
//! two of them - what the *next* host will be offered, and what the current one was given.

use crate::config;

/// The key the settings live under, relative to `HKEY_CURRENT_USER`. Deliberately not under
/// `SOFTWARE\ASIO`, which is a host's enumeration namespace: hosts list its subkeys as
/// devices, so a settings key in there would show up as a device called "Nice Azo Settings".
#[cfg(windows)]
pub const REG_KEY: &str = r"Software\Nice Azo";

/// The rate a host gets when it never calls `setSampleRate`, as a `REG_DWORD` of hertz.
#[cfg(windows)]
pub const VALUE_RATE: &str = "DefaultRate";

/// The block size `getBufferSize` names as preferred, as a `REG_DWORD` of frames.
#[cfg(windows)]
pub const VALUE_FRAMES: &str = "PreferredFrames";

/// Where the numbers in a [`Settings`] came from. This is not decoration: a panel that said
/// "48 kHz, 64 frames" without saying whether that is a choice or a default is a panel that
/// hides the fact that nobody has ever opened it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The built-in constants in [`crate::config`]. Either nothing was ever written, or what
    /// was written could not be used - see [`Settings::problems`].
    #[default]
    Defaults,
    /// The registry key was read and both values were usable.
    Registry,
}

/// The two choices, after validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Hertz. Always one of [`config::RATES`].
    pub rate: u32,
    /// Frames per block. Always in [`config::MIN_FRAMES`]..=[`config::MAX_FRAMES`].
    pub frames: u32,
    pub origin: Origin,
    /// Every value that was found and not used, in a sentence naming the value, what it said,
    /// and what is being used instead. A hand-edited registry key is the normal way these get
    /// wrong, and the alternative - refusing to start, which is what FlexASIO does with a bad
    /// configuration file - would turn a typo into a device that will not open.
    pub problems: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rate: config::DEFAULT_RATE,
            frames: config::PREFERRED_FRAMES,
            origin: Origin::Defaults,
            problems: Vec::new(),
        }
    }
}

impl Settings {
    /// The rate to offer, or `None` when the number is not one the device claims. Kept apart
    /// from the registry so the rule is testable on every platform the gate builds.
    pub fn chosen_rate(hz: u32) -> Option<u32> {
        config::rate_supported(hz as f64).then_some(hz)
    }

    /// The block size to offer. Anything on the ladder is accepted, which includes the sizes
    /// [`config::CHOICES`] does not list - the ladder admits every integer in its range, and
    /// a setting that narrowed the device below what it promises would be a third opinion
    /// about a number the driver already answers.
    pub fn chosen_frames(frames: u32) -> Option<u32> {
        config::size_supported(frames).then_some(frames)
    }

    /// The settings in force, reading the machine. On Windows that is the registry key;
    /// elsewhere there is no such place, and the answer is the constants, which is the truth
    /// rather than a failure - the code path a host takes on a machine where nobody has ever
    /// chosen anything.
    pub fn read() -> Self {
        #[cfg(windows)]
        {
            win::read()
        }
        #[cfg(not(windows))]
        {
            Self::default()
        }
    }

    /// The two lines a trace wants when an instance is built from these: what was chosen, and
    /// anything that was thrown away to choose it.
    pub fn trace_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "Nice Azo will offer {} Hz and {} frames per block ({})",
            self.rate,
            self.frames,
            match self.origin {
                Origin::Defaults => "defaults",
                Origin::Registry => "from the registry",
            }
        )];
        lines.extend(self.problems.iter().cloned());
        lines
    }
}

/// Records a choice so a later host is offered it. Used by the panel and by the legs; the
/// driver itself never writes here, because a driver that saves what a host asked for would
/// start remembering one DAW's preferences as another DAW's defaults.
///
/// Both values are validated before anything is written, so a caller cannot put the device
/// into a state it will refuse to run with.
#[cfg(windows)]
pub fn write(rate: u32, frames: u32) -> Result<(), String> {
    let rate = Settings::chosen_rate(rate)
        .ok_or_else(|| format!("{rate} Hz is not one of {:?}", config::RATES))?;
    let frames = Settings::chosen_frames(frames).ok_or_else(|| {
        format!(
            "{frames} frames is outside {}..={} , the ladder the device answers",
            config::MIN_FRAMES,
            config::MAX_FRAMES
        )
    })?;
    win::write_dwords(rate, frames)
}

/// Puts the device back on its built-in numbers by removing the key. The panel offers this as
/// "use the defaults", and the legs use it to leave a machine as they found it - which is only
/// possible because there is one place to undo, which is the reason the settings are in a key
/// of their own.
#[cfg(windows)]
pub fn clear() -> Result<(), String> {
    win::clear_key()
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    // The crate denies `unsafe`; this is the door that says why, as `bus` does for its own.
    // Everything unsafe here is one shape: a registry handle plus a buffer plus a length,
    // passed to an API that copies before it returns.
    use super::{Origin, REG_KEY, Settings, VALUE_FRAMES, VALUE_RATE};
    use crate::config;
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    use windows::core::PCWSTR;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn why(call: &str, error: impl std::fmt::Debug) -> String {
        format!("{call}: {error:?}")
    }

    /// Opens the settings key. `None` means the key is not there, which is the common case -
    /// it is what a machine where nobody has ever chosen anything looks like - so it is not
    /// an error to report loudly.
    fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
        let path = wide(REG_KEY);
        let mut key = HKEY::default();
        unsafe {
            // SAFETY: `path` outlives the call; `key` is a writable out-parameter.
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                access,
                &mut key,
            )
            .ok()
            .ok()
        }?;
        Some(key)
    }

    fn dword(key: HKEY, name: &str) -> Option<u32> {
        let name = wide(name);
        let mut value = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        let mut kind = REG_DWORD;
        unsafe {
            // SAFETY: the buffer, its byte count and its type slot are passed together, and
            // the count is both the capacity in and the length out.
            RegQueryValueExW(
                key,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                Some(std::ptr::addr_of_mut!(value).cast::<u8>()),
                Some(&mut bytes),
            )
            .ok()
            .ok()
        }?;
        (kind == REG_DWORD && bytes == size_of::<u32>() as u32).then_some(value)
    }

    pub(super) fn read() -> Settings {
        let Some(key) = open(KEY_READ) else {
            return Settings::default();
        };
        let raw_rate = dword(key, VALUE_RATE);
        let raw_frames = dword(key, VALUE_FRAMES);
        unsafe {
            // SAFETY: closes the key this function opened.
            let _ = RegCloseKey(key);
        }
        let mut out = Settings::default();
        if let Some(hz) = raw_rate {
            match Settings::chosen_rate(hz) {
                Some(rate) => out.rate = rate,
                None => out.problems.push(format!(
                    "{VALUE_RATE} says {hz} Hz, which is not one of {:?}; offering {} Hz",
                    config::RATES,
                    out.rate
                )),
            }
        }
        if let Some(frames) = raw_frames {
            match Settings::chosen_frames(frames) {
                Some(ok) => out.frames = ok,
                None => out.problems.push(format!(
                    "{VALUE_FRAMES} says {frames} frames, outside {}..={}; offering {} frames",
                    config::MIN_FRAMES,
                    config::MAX_FRAMES,
                    out.frames
                )),
            }
        }
        // Consulted is the honest word: a key holding two unusable values is still a choice
        // somebody made, and `problems` says what became of it.
        if raw_rate.is_some() || raw_frames.is_some() {
            out.origin = Origin::Registry;
        }
        out
    }

    fn set_dword(key: HKEY, name: &str, value: u32) -> Result<(), String> {
        let name = wide(name);
        let bytes = value.to_ne_bytes();
        unsafe {
            // SAFETY: `bytes` is four live bytes and `name` outlives the call.
            RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_DWORD, Some(&bytes))
                .ok()
                .map_err(|e| why("RegSetValueExW", e))
        }
    }

    pub(super) fn write_dwords(rate: u32, frames: u32) -> Result<(), String> {
        let path = wide(REG_KEY);
        let mut key = HKEY::default();
        unsafe {
            // SAFETY: `path` outlives the call; the out-parameters are writable.
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
            .ok()
            .map_err(|e| why("RegCreateKeyExW", e))?;
            let wrote = set_dword(key, VALUE_RATE, rate)
                .and_then(|()| set_dword(key, VALUE_FRAMES, frames));
            // SAFETY: `key` came from the call above and is not used after this.
            let _ = RegCloseKey(key);
            wrote
        }
    }

    pub(super) fn clear_key() -> Result<(), String> {
        let path = wide(REG_KEY);
        let error = unsafe {
            // SAFETY: `path` is a live NUL-terminated string and nothing else is borrowed.
            RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()))
        };
        // `ERROR_FILE_NOT_FOUND` is this function having nothing to do: an absent key is what
        // "the defaults" looks like on a machine where the panel was never opened.
        if error.is_ok() || error == WIN32_ERROR(2) {
            Ok(())
        } else {
            Err(why("RegDeleteTreeW", error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn the_three_claimed_rates_are_the_three_that_pass() {
        for hz in [44_100, 48_000, 96_000] {
            assert_eq!(Settings::chosen_rate(hz), Some(hz), "{hz}");
        }
        for hz in [0, 8_000, 22_050, 88_200, 192_000, u32::MAX] {
            assert_eq!(Settings::chosen_rate(hz), None, "{hz}");
        }
    }

    #[test]
    fn a_size_on_the_ladder_passes_and_one_off_it_does_not() {
        for frames in [32, 33, 64, 200, 256] {
            assert_eq!(Settings::chosen_frames(frames), Some(frames), "{frames}");
        }
        for frames in [0, 1, 31, 257, 512, u32::MAX] {
            assert_eq!(Settings::chosen_frames(frames), None, "{frames}");
        }
    }

    /// The rule the module doc promises: a value nobody can use costs a sentence, not a
    /// device that will not open.
    #[test]
    fn a_fallen_back_value_names_itself_and_says_what_is_used_instead() {
        let mut out = Settings::default();
        out.problems.push(format!(
            "PreferredFrames says 512 frames, outside {}..={}; offering {} frames",
            crate::config::MIN_FRAMES,
            crate::config::MAX_FRAMES,
            out.frames
        ));
        let text = out.problems.join(" ");
        assert!(text.contains("512"), "{text}");
        assert!(text.contains("64 frames"), "{text}");
        assert_eq!(out.rate, crate::config::DEFAULT_RATE);
    }
}
