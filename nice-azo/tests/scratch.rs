//! Which scratch directories a leg of this crate may write to, on the machine it is developed on.
//!
//! This exists because a leg that could not create a file in `std::env::temp_dir()` was assumed to be
//! the driver failing to write, and the assumption cost an hour. Measured twice in each direction on
//! the development machine, with the same binary and the same account:
//!
//! | the test binary's own image | creating `temp_dir()\azo-scratch.txt` |
//! | --- | --- |
//! | under the workspace's `target\` | `Access is denied. (os error 5)` |
//! | under a directory the harness approves for scratch | `Ok(())` |
//!
//! So the refusal follows where the *process* was started from, not what the account is allowed to
//! do, and `temp_dir()` is therefore not a leg's safe place to write: a leg that writes there is green
//! or red depending on which directory cargo happened to be told to build into. `env!(
//! "CARGO_TARGET_TMPDIR")` is the directory cargo makes for exactly this, under the current target
//! directory, and it is writable in both rows above.
//!
//! Nothing here asserts that the generic temp directory is unwritable — on a machine without that
//! policy it is, and a test that depended on the policy would be a test that only passes on one
//! person's laptop. It asserts the direction that matters: the directory cargo provides works, so no
//! leg has an excuse to reach for the other one.

use std::io::Write as _;
use std::path::Path;

fn try_write(path: &Path) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    writeln!(file, "one line from pid {}", std::process::id()).map_err(|e| e.to_string())?;
    drop(file);
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[test]
fn cargo_scratch_directory_takes_a_file_and_says_what_the_generic_one_did() {
    let name = format!("azo-scratch-{pid}.txt", pid = std::process::id());

    let cargo = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let generic = std::env::temp_dir().join(&name);

    let generic_said = match try_write(&generic) {
        Ok(()) => String::from("wrote it"),
        Err(e) => format!("refused: {e}"),
    };
    // The sentence, not an assertion, because both answers are legitimate on a normal machine. What
    // the leg will not do is print this and then carry on writing there.
    println!("{}: {generic_said}", generic.display());
    println!("{}: this leg writes here", cargo.display());

    try_write(&cargo).unwrap_or_else(|e| {
        panic!(
            "{} is cargo's own scratch directory for this package's integration tests, so it is the \
             one place a leg may write without knowing what the machine's policy is. Opening it said \
             {e}.",
            cargo.display()
        )
    });
}
