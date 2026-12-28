#![cfg(windows)]

//! The two keys a host reads, rendered and read back.
//!
//! `install` itself cannot be tested from an ordinary account — it writes `HKLM` — but the text
//! `--print` gives a user to paste into an elevated prompt can, and has to be: a path in a build
//! directory is a row of backslashes, and `.reg` files do not forgive getting that wrong.

use niceazo::sys::CLSID_NICE_AZO;
use niceazo::win::register;
use std::path::Path;

#[test]
fn a_printed_registry_file_quotes_the_path_once_and_doubles_its_backslashes() {
    let text = register::print(Path::new(r"C:\build\release\niceazo.dll"));
    let server = text
        .lines()
        .find(|line| line.starts_with("@="))
        .expect("the InprocServer32 default value");
    assert_eq!(server, r#"@="C:\\build\\release\\niceazo.dll""#);
    assert!(
        !text.contains(r#""""#),
        "a doubled quote is a path the registry will store with quotes in it, which is the \
         difference between a device that loads and one that does not: {text}"
    );
}

#[test]
fn a_printed_registry_file_names_the_class_the_object_answers_to() {
    // The value written here has to be the value `query_interface` accepts, or a host reads
    // the CLSID out of the registry, hands it back as an interface id, and is refused.
    let text = register::print(Path::new("niceazo.dll"));
    let clsid = CLSID_NICE_AZO.to_reg_string();
    assert!(text.contains(&format!("\"CLSID\"=\"{clsid}\"")), "{text}");
    assert!(
        !text.contains(&format!(r#"[HKEY_LOCAL_MACHINE\SOFTWARE\ASIO\{clsid}"#)),
        "the class belongs under CLSID, not under the ASIO list: {text}"
    );
    assert!(
        text.contains(r#"[HKEY_LOCAL_MACHINE\SOFTWARE\ASIO\Nice Azo]"#),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            r#"[HKEY_LOCAL_MACHINE\SOFTWARE\Classes\CLSID\{clsid}\InprocServer32]"#
        )),
        "{text}"
    );
    assert!(text.contains(r#""ThreadingModel"="Apartment""#), "{text}");
    // An exact line, deliberately, where this file used to settle for "the text mentions the
    // name". `Description` is the string a settings file stores and the rack's host compares to
    // it with `==`, refusing to guess when it misses (`nice-common/src/devices.rs:523-537`), so
    // a value of `Nice Azo (rack output bus)` satisfied a `contains` check while making the
    // device unselectable by the name everyone uses — listed in the dropdown, and returning an
    // empty rate list, an empty buffer list and no channels to every query. `contains` could not
    // have caught that; this can.
    assert_eq!(
        text.lines()
            .find(|line| line.starts_with("\"Description\"="))
            .expect("the value a host reports the driver by"),
        r#""Description"="Nice Azo""#,
        "{text}"
    );
}

#[test]
fn reading_the_registration_back_never_fails_because_the_device_is_absent() {
    // `status` is the first thing a confused user runs, on a machine where the answer is most
    // often "not registered at all". That is data, not an error.
    let status = register::status().expect("reading a key that may not exist is not a failure");
    if !status.asio_key {
        assert!(status.clsid.is_none() && status.description.is_none());
    }
}
