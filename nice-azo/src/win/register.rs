//! Putting this DLL where an ASIO host can find it, and taking it back out again.
//!
//! Two keys, both of which every host of consequence reads:
//!
//! ```text
//! HKLM\SOFTWARE\ASIO\Nice Azo
//!     CLSID       = {7A5C1E30-…}
//!     Description = Nice Azo
//! HKLM\SOFTWARE\Classes\CLSID\{7A5C1E30-…}\InprocServer32
//!     (default)     = C:\…\niceazo.dll
//!     ThreadingModel = Apartment
//! ```
//!
//! The names are not this crate's invention. cwASIO's driver guide states the first key and
//! its two values, and this repository's own host reads exactly those two case-insensitively
//! as `clsid` and `description` (`azo-0.6.1/src/driver.rs:138-150`), so the spelling that puts
//! the device in a DAW's list is the same one that puts it in the rack's device dropdown.
//!
//! `Description` is an identity, not a caption. It is the string a host reports the driver by,
//! the string a settings file stores, and this repository's host compares a saved setting to it
//! with `==` and refuses to guess when it does not match (`nice-common/src/devices.rs:523-537`).
//! It used to carry a parenthetical — "Nice Azo (rack output bus)" — and the measured result was
//! the worst kind of failure: the device was listed, and every capability query for the name
//! everyone uses came back empty. So this file writes `DRIVER_NAME` and nothing else, and what
//! the device is for is prose in `README.md` instead of part of a key.
//!
//! `ThreadingModel = Apartment` is the COM requirement that makes `CoCreateInstance` work, and
//! it is also the promise the driver object keeps: one thread, the one that called `init`.
//!
//! Under `HKLM`, which means elevation. A per-user install is not available for the hosts that
//! matter: this repository's own host opens `LOCAL_MACHINE` and nothing else, so an `HKCU`
//! registration would be invisible to the rack. `install` therefore says so in a sentence when
//! the write is refused, and `print` renders the two keys it would have written so a user can
//! paste them into an elevated prompt.

#![allow(
    unsafe_code,
    reason = "registry calls, and a descriptor read back as UTF-16"
)]

use crate::config::{DRIVER_NAME, REG_ASIO_KEY, REG_CLSID_KEY};
use crate::sys::CLSID_NICE_AZO;
use std::fmt::Debug;
use std::path::Path;
use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::PCWSTR;

/// What a successful install wrote, for a log line and for `status` to compare against.
#[derive(Debug, Clone)]
pub struct Installed {
    pub asio_key: String,
    pub clsid_key: String,
    pub dll: String,
}

/// Where the device is registered, if it is.
#[derive(Debug, Default, Clone)]
pub struct Status {
    pub asio_key: bool,
    pub clsid: Option<String>,
    pub description: Option<String>,
    pub server: Option<String>,
    pub threading_model: Option<String>,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The path to register: absolute, and without the `\\?\` prefix that `canonicalize` adds.
///
/// Canonicalizing is the part that matters: `--dll` may be relative, and the string is loaded
/// much later by a host whose working directory is nobody's guess. The prefix is that call's
/// excess — a verbatim path that no other driver on a machine carries, that a user cannot paste
/// into Explorer, and that `print` has never emitted, so leaving it in would have `install` and
/// `install --print` writing two different strings into one key. A `.reg` file's own path syntax
/// has no form for it either.
fn server_path(dll: &Path) -> Result<String, String> {
    let full = dll
        .canonicalize()
        .map_err(|e| why(&dll.display().to_string(), e))?
        .display()
        .to_string();
    Ok(unverbatim(&full))
}

/// The plain spelling of a path that may have arrived from `canonicalize`. `\\?\C:\…` means
/// `C:\…`; `\\?\UNC\server\share` is the same prefix's spelling for a network share and means
/// `\\server\share`.
fn unverbatim(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    }
}

/// An API failure with the call that caused it in front of it. Every error in this file is
/// something a user has to act on — elevate, close the DAW, delete a stale key — so none of
/// them may arrive as a bare code.
fn why(call: &str, error: impl Debug) -> String {
    format!("{call}: {error:?}")
}

/// Writes one `REG_SZ`. `None` for the value name is the key's default value, which is how
/// `InprocServer32` carries the DLL path.
fn set_string(key: HKEY, name: Option<&str>, value: &str) -> Result<(), String> {
    let data = wide(value);
    let bytes = unsafe {
        // SAFETY: a `Vec<u16>` seen as its own bytes; the length is the buffer's length in
        // bytes, and the callee copies before this returns.
        std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2)
    };
    let name = wide(name.unwrap_or(""));
    unsafe {
        // SAFETY: `data` and `name` outlive the call; `key` is live.
        RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes))
            .ok()
            .map_err(|e| why("RegSetValueExW", e))
    }
}

/// Reads one `REG_SZ`. An absent value and an empty one are the same answer to a caller asking
/// "is this device registered, and at what".
fn read_string(key: HKEY, name: &str) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut kind = REG_SZ;
    let mut bytes = (buffer.len() * 2) as u32;
    let name = wide(name);
    unsafe {
        // SAFETY: the buffer, its type slot and its byte count are passed together, as the API
        // requires; `bytes` is both the capacity in and the length out.
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr().cast::<u8>()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.is_empty()).then_some(text)
}

/// Opens, creating if needed, one key under `HKLM` in the 64-bit view this DLL is built for.
/// The caller closes what comes back.
fn create(path: &str) -> Result<HKEY, String> {
    let path_w = wide(path);
    let mut key = HKEY::default();
    unsafe {
        // SAFETY: `path_w` outlives the call; the out-parameters are writable.
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_WOW64_64KEY,
            None,
            &mut key,
            None,
        )
        .ok()
        .map(|()| key)
        .map_err(|e| why(path, e))
    }
}

fn open(path: &str) -> Option<HKEY> {
    let path_w = wide(path);
    let mut key = HKEY::default();
    unsafe {
        // SAFETY: as in `create`.
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path_w.as_ptr()),
            None,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
        .ok()
        .ok()
        .map(|()| key)
    }
}

/// Registers the device. Elevation is required; the message says so rather than reporting an
/// access code, because an access code is not actionable and "elevate, or run `--print`" is.
pub fn install(dll: &Path) -> Result<Installed, String> {
    let clsid = CLSID_NICE_AZO.to_reg_string();
    let asio_key = format!(r"{REG_ASIO_KEY}\{DRIVER_NAME}");
    let clsid_key = format!(r"{REG_CLSID_KEY}\{clsid}");
    let server_key = format!(r"{clsid_key}\InprocServer32");
    let dll = server_path(dll)?;

    let asio = create(&asio_key)?;
    let wrote = (|| {
        set_string(asio, Some("CLSID"), &clsid)?;
        // Exactly `DRIVER_NAME`, and not `DRIVER_NAME` plus a phrase about what the device is:
        // this value is the device's name as a host reports it, and this repository's host
        // matches a saved setting against it with `==`, refusing to guess when it does not
        // match (`nice-common/src/devices.rs:523-537`). A parenthetical here was measured: the
        // driver stayed in the dropdown, and every capability query for `Nice Azo` came back
        // empty — a device present and unusable. What the device is belongs in this file.
        set_string(asio, Some("Description"), DRIVER_NAME)
    })();
    unsafe {
        // SAFETY: `asio` came from `create` and is not used after this.
        let _ = RegCloseKey(asio);
    }
    wrote?;

    let server = create(&server_key)?;
    let wrote = (|| {
        set_string(server, None, &dll)?;
        set_string(server, Some("ThreadingModel"), "Apartment")
    })();
    unsafe {
        // SAFETY: as above.
        let _ = RegCloseKey(server);
    }
    wrote?;

    Ok(Installed {
        asio_key,
        clsid_key,
        dll,
    })
}

/// The code `RegDeleteTreeW` answers with when there was nothing to delete.
const NOT_FOUND: WIN32_ERROR = WIN32_ERROR(2);

/// Removes both keys — whole subtrees, because a half-registered device is a device that shows
/// up in a list and then fails to open. Uninstalling something that was never installed is
/// success by any reasonable reading, so "not found" is not an error here.
pub fn uninstall() -> Result<(), String> {
    let clsid = CLSID_NICE_AZO.to_reg_string();
    let asio = wide(&format!(r"{REG_ASIO_KEY}\{DRIVER_NAME}"));
    let server = wide(&format!(r"{REG_CLSID_KEY}\{clsid}"));
    let (asio_gone, server_gone) = unsafe {
        // SAFETY: both names outlive the calls.
        (
            RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(asio.as_ptr())),
            RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(server.as_ptr())),
        )
    };
    for (what, error) in [
        ("deleting the ASIO key", asio_gone),
        ("deleting the class key", server_gone),
    ] {
        if error != NOT_FOUND {
            error.ok().map_err(|e| why(what, e))?;
        }
    }
    Ok(())
}

/// Reads the registration back. This is what lets `nice-azo-ctl status` tell a user
/// "registered, and pointing at a DLL that no longer exists" — the state a build directory
/// leaves after a `cargo clean`, and the most confusing failure a driver can have.
pub fn status() -> Result<Status, String> {
    let clsid = CLSID_NICE_AZO.to_reg_string();
    let mut out = Status::default();
    if let Some(key) = open(&format!(r"{REG_ASIO_KEY}\{DRIVER_NAME}")) {
        out.asio_key = true;
        out.clsid = read_string(key, "CLSID");
        out.description = read_string(key, "Description");
        unsafe {
            // SAFETY: opened just above and used only for those two reads.
            let _ = RegCloseKey(key);
        }
    }
    if let Some(key) = open(&format!(r"{REG_CLSID_KEY}\{clsid}\InprocServer32")) {
        out.server = read_string(key, "");
        out.threading_model = read_string(key, "ThreadingModel");
        unsafe {
            // SAFETY: opened just above.
            let _ = RegCloseKey(key);
        }
    }
    Ok(out)
}

/// The two keys as text, for `--print`: someone who cannot elevate can still see exactly what
/// would change and do it themselves.
///
/// The path is escaped the way a `.reg` file wants it — one pair of quotes, every backslash
/// doubled — because this text is meant to be pasted into an elevated prompt, and a path in a
/// build directory is nothing but backslashes.
pub fn print(dll: &Path) -> String {
    let clsid = CLSID_NICE_AZO.to_reg_string();
    // The same path `install` would register, so that the text a user pastes and the key the
    // tool writes cannot drift. `or_else` rather than `?` because `print` is also what a user
    // runs before the DLL exists, to see what is coming.
    let dll = server_path(dll)
        .unwrap_or_else(|_| dll.display().to_string())
        .replace('\\', "\\\\");
    format!(
        r#"Windows Registry Editor Version 5.00

[HKEY_LOCAL_MACHINE\{REG_ASIO_KEY}\{DRIVER_NAME}]
"CLSID"="{clsid}"
"Description"="{DRIVER_NAME}"

[HKEY_LOCAL_MACHINE\{REG_CLSID_KEY}\{clsid}\InprocServer32]
@="{dll}"
"ThreadingModel"="Apartment"
"#
    )
}

#[cfg(test)]
mod tests {
    use super::{server_path, unverbatim};

    #[test]
    fn a_verbatim_path_is_written_the_way_a_person_would_type_it() {
        assert_eq!(
            unverbatim(r"\\?\C:\build\niceazo.dll"),
            r"C:\build\niceazo.dll"
        );
        assert_eq!(
            unverbatim(r"\\?\UNC\nas\audio\niceazo.dll"),
            r"\\nas\audio\niceazo.dll"
        );
        // A path that never went near `canonicalize` — which is every path a user typed — comes
        // out untouched, including one that merely contains the prefix somewhere later on.
        assert_eq!(unverbatim(r"C:\x\?y.dll"), r"C:\x\?y.dll");
        assert_eq!(
            unverbatim(r"C:\build\\\?\niceazo.dll"),
            r"C:\build\\\?\niceazo.dll"
        );
    }

    #[test]
    fn the_registered_path_is_absolute_and_still_names_the_same_file() {
        // Whatever `canonicalize` does to this machine's paths — drive letter case, a user name
        // with a space in it, a substituted `target` directory — the string that ends up in
        // `InprocServer32` has to be one that opens. That is the only property a host cares
        // about, and it is the one the `\\?\` form puts in doubt for the humans reading the key.
        let exe = std::env::current_exe().expect("this test's own executable");
        let text = server_path(&exe).expect("an existing path");
        assert!(std::path::Path::new(&text).is_absolute(), "{text}");
        assert!(!text.starts_with(r"\\?\"), "{text}");
        assert!(
            std::fs::metadata(&text).is_ok(),
            "{text} does not name a file, so no host could load it"
        );
    }
}
