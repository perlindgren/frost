//! The file half of the driver's trace, checked without a host, a monitor or elevation.
//!
//! [`niceazo::log`] exists because the debug-monitor half was measured to carry nothing on the build
//! this device was developed on (the table in `win::debug`'s docs), so the channel that is left has to
//! be trustworthy on its own terms. Two of those terms are worth more than the write itself: the
//! channel is off until a person names a file, and turning it on twice does not lose the first
//! file's contents. A driver writing to disk inside somebody else's process is only acceptable while
//! both hold, which is why they are asserted rather than left to be visible in the code.
//!
//! One leg, deliberately: it changes the process environment, and `std::env::set_var` is `unsafe` in
//! edition 2024 exactly because another thread may be reading it. A second leg in this same binary
//! would need `--test-threads=1` to be honest about that, and a leg that needs a flag to be correct is
//! a leg that will eventually be run without it.

use std::path::PathBuf;

/// `(the driver's line, the file it went to)`.
fn write_one(path: &PathBuf, text: &str) {
    unsafe {
        // SAFETY: this binary has one leg and one thread (see the module docs), so nothing else reads
        // the environment while it is being changed.
        std::env::set_var(niceazo::log::PATH_ENV, path);
    }
    niceazo::log::line(text);
}

#[test]
fn the_file_trace_is_off_until_a_path_is_named_and_appends_when_it_is_not() {
    // Cargo's own scratch directory for this package's integration tests, not `temp_dir()`: a name
    // under the generic temp directory makes this leg a hostage to whatever the account running it may
    // or may not write there, which is a failure that looks exactly like the driver not writing.
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("nice-azo-log-{pid}.txt", pid = std::process::id()));
    let _ = std::fs::remove_file(&path);

    // Off: the variable is absent, and a call must not leave a file behind. This is the state a driver
    // is loaded into by default, and the one that must stay free of side effects.
    unsafe {
        // SAFETY: one leg, one thread, as above.
        std::env::remove_var(niceazo::log::PATH_ENV);
    }
    niceazo::log::line("nothing should be written to anything");
    assert!(
        !path.exists(),
        "with {} unset, `line` created {} anyway",
        niceazo::log::PATH_ENV,
        path.display()
    );

    // Also off: present and blank. `setx VAR ""` leaves a variable that is set, and a path of `" "` is
    // not a file anybody meant.
    unsafe {
        // SAFETY: one leg, one thread, as above.
        std::env::set_var(niceazo::log::PATH_ENV, "   ");
    }
    niceazo::log::line("still nothing");
    assert!(
        !path.exists(),
        "a blank {} is the instruction to leave the filesystem alone",
        niceazo::log::PATH_ENV
    );

    // On: two lines, both kept, in the order they were made — a channel that truncated on every call
    // would read as a host that only asked once.
    write_one(&path, "the first thing a host was asked");
    write_one(&path, "the second thing a host was asked");
    let written = std::fs::read_to_string(&path).expect("the file this leg turned on");
    println!("--- {}", path.display());
    print!("{written}");
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), 2, "two calls, two lines:\n{written}");
    assert!(lines[0].ends_with("the first thing a host was asked"));
    assert!(lines[1].ends_with("the second thing a host was asked"));
    for line in &lines {
        // Split rather than searched, because both halves are being claimed: a stamp that says *when*,
        // and a pid that says *who*. The shape of the stamp is left to the platform — Windows stamps
        // with a local date and time because that is what a host's log uses, and the portable stamp is
        // a millisecond count, which orders lines and nothing more.
        let (stamp, rest) = line
            .split_once("  pid ")
            .unwrap_or_else(|| panic!("a line with no stamp and no pid: {line}"));
        assert!(
            stamp
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_digit()),
            "the line does not begin with a time: {line}"
        );
        assert!(
            rest.starts_with(&format!("{:>6}  ", std::process::id())),
            "a line that does not say which process wrote it cannot be read when two hosts share a \
             file: {line}"
        );
    }

    let _ = std::fs::remove_file(&path);
    unsafe {
        // SAFETY: one leg, one thread, as above. And the channel is closed afterwards so nothing later
        // in this process leaves lines in a file nobody reads.
        std::env::remove_var(niceazo::log::PATH_ENV);
    }
}
