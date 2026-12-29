//! The device's own command line: register it, unregister it, and read what the shared page
//! says about who is using it.
//!
//! There is no control panel inside the driver DLL (`win::object::control_panel` explains
//! why), and this is where that state goes instead. It is also the tool that turns "OBS shows
//! silence" into a sentence: the bus header knows whether the rack is feeding, how long ago
//! it last published, and how far behind each reader is.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use niceazo::win::register;
    use std::path::PathBuf;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("status");
    let dll = args
        .iter()
        .position(|a| a == "--dll")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("niceazo.dll")))
                .unwrap_or_else(|| PathBuf::from("niceazo.dll"))
        });

    match command {
        "install" => {
            if args.iter().any(|a| a == "--print") {
                print!("{}", register::print(&dll));
                return Ok(());
            }
            match register::install(&dll) {
                Ok(done) => println!(
                    "registered {}\n  {}\n  {} -> {}",
                    niceazo::config::DRIVER_NAME,
                    done.asio_key,
                    done.clsid_key,
                    done.dll
                ),
                Err(e) => eprintln!(
                    "{e}\n\nHKLM needs an elevated prompt. `nice-azo-ctl install --print` \
                     writes the two keys it would have made."
                ),
            }
        }
        "uninstall" => match register::uninstall() {
            Ok(()) => println!("unregistered {}", niceazo::config::DRIVER_NAME),
            Err(e) => eprintln!("{e}"),
        },
        "watch" => {
            // The two knobs, spelled out, because a `watch` that ignores the flags it was given
            // and loops forever is a trap: `watch --every 1s --for 6s` reads as obvious, is not
            // what this program takes, and used to run until somebody killed it.
            let pace = match pace(&args) {
                Ok(pace) => pace,
                Err(e) => {
                    eprintln!(
                        "{e}\n  usage: nice-azo-ctl watch [--every <milliseconds>] [--for <seconds>]"
                    );
                    std::process::exit(2);
                }
            };
            let (every, limit) = pace;
            let began = std::time::Instant::now();
            loop {
                show_bus()?;
                if limit.is_some_and(|secs| began.elapsed().as_secs() >= secs) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(every));
            }
        }
        "trace" => {
            // The driver's one log route is `OutputDebugString`, and this is the reader for it: the
            // sentences written there are the only account anywhere of what a host asked for and
            // what the device answered, which is the difference between "OBS cannot open this
            // device" and "OBS asked for 512 frames and the ladder stops at 256". It needs no
            // configuration and no installation; it needs no elevation either, but elevation decides
            // how much of the session it can see, which is why it says so on the first line. And it
            // reads writers other than this driver's, which is what `--grep` is for.
            let (needle, limit) = match listening(&args) {
                Ok(parsed) => parsed,
                Err(e) => {
                    eprintln!(
                        "{e}\n  usage: nice-azo-ctl trace [--grep <text>] [--all] [--for <seconds>]"
                    );
                    std::process::exit(2);
                }
            };
            let listener = match niceazo::win::debug::Listener::open() {
                Ok(listener) => listener,
                Err(e) => {
                    eprintln!("no debug route could be registered: {e}");
                    std::process::exit(1);
                }
            };
            // Which of the two spellings of the four names this ended up being is not a detail: a
            // monitor in the session namespace sees this session's writers and nothing else, and on
            // a build where kernel32 hands its lines to the global objects it sees nothing at all.
            // An empty window is only evidence about the driver once the person looking at it knows
            // which window it is, so the window is named before anything is waited for.
            let filter = match &needle {
                Some(text) => format!("lines containing `{text}`"),
                None => String::from("every line"),
            };
            match listener.namespace() {
                "global" => println!(
                    "listening for {filter} in the global namespace, which is every session's \
                     writers — Ctrl-C to stop"
                ),
                _ => println!(
                    "listening for {filter} in this session's namespace only — Ctrl-C to stop\n  \
                     if nothing appears, this Windows build may hand its lines to the global \n  \
                     objects instead, which only an elevated process can register: run this from \n  \
                     an elevated prompt, or use DebugView"
                ),
            }
            let began = std::time::Instant::now();
            loop {
                if let Some(line) = listener.next(std::time::Duration::from_millis(500)) {
                    if needle
                        .as_ref()
                        .is_some_and(|needle| !line.text.contains(needle.as_str()))
                    {
                        continue;
                    }
                    println!(
                        "t+{:>6} ms  pid {:>6}  {}",
                        began.elapsed().as_millis(),
                        line.pid,
                        line.text
                    );
                }
                if limit.is_some_and(|secs| began.elapsed().as_secs() >= secs) {
                    return Ok(());
                }
            }
        }
        "log" => {
            // The second channel, and on the build where the debug route caught nothing this is the
            // one that works: the driver appends to a file whose path the *user* named in
            // `NICE_AZO_TRACE` (see [`niceazo::log`]), and this prints it. Both halves matter — a
            // driver-side channel nobody can read is a secret, and a reader that silently prints
            // nothing when the channel is off is how a person ends up believing the driver was
            // quiet. So the off state is a sentence, not an empty window.
            let (path, follow, limit) = match logged(&args) {
                Ok(parsed) => parsed,
                Err(e) => {
                    eprintln!(
                        "{e}\n  usage: nice-azo-ctl log [<file>] [--follow] [--for <seconds>]"
                    );
                    std::process::exit(2);
                }
            };
            let path = match path {
                Some(path) => path,
                None => {
                    // Naming the variable in the message is the point: without it the reader has no
                    // way to find out that the channel is off rather than unwritten.
                    eprintln!(
                        "no file to read: `{}` is not set and no path was given.\n  \
                         to turn the driver's file trace on, name a file and restart the host:\n  \
                         \x20   setx {} \"C:\\path\\to\\azo.log\"\n  \
                         the variable reaches hosts started after that, so the host has to be \
                         restarted; the driver only appends, and it never creates a file in a place \n  \
                         this message did not name.",
                        niceazo::log::PATH_ENV,
                        niceazo::log::PATH_ENV
                    );
                    std::process::exit(1);
                }
            };
            if !std::path::Path::new(&path).exists() {
                // The variable being set is not the same claim as the file existing: nothing has
                // written to it yet, which usually means no host has loaded the driver since.
                println!("{path} does not exist yet.");
                println!(
                    "  the driver creates it the first time it traces something, which is when a \
                     host\n  opens the device: start the host and look again."
                );
                return Ok(());
            }
            use std::io::Write as _;
            let began = std::time::Instant::now();
            let mut printed = 0usize;
            loop {
                let bytes = std::fs::read(&path)?;
                if bytes.len() > printed {
                    // Appended bytes only, in order, so `--follow` reads like a tail rather than a
                    // growing dump. The lines are ASCII this crate wrote; lossy is a guard against a
                    // half-written line at the end of a read, not an expected path.
                    print!("{}", String::from_utf8_lossy(&bytes[printed..]));
                    let _ = std::io::stdout().flush();
                    printed = bytes.len();
                }
                if !follow {
                    return Ok(());
                }
                if limit.is_some_and(|secs| began.elapsed().as_secs() >= secs) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
        _ => {
            let registered = register::status()?;
            println!(
                "{}: {}{}",
                niceazo::config::DRIVER_NAME,
                if registered.asio_key {
                    "registered"
                } else {
                    "not registered"
                },
                if registered.asio_key {
                    ""
                } else {
                    " — run `nice-azo-ctl install`"
                }
            );
            if let Some(clsid) = &registered.clsid {
                println!("  CLSID       {clsid}");
            }
            if let Some(description) = &registered.description {
                println!("  Description {description}");
            }
            if let Some(server) = &registered.server {
                let exists = std::path::Path::new(server).exists();
                println!(
                    "  Server      {server}{}",
                    if exists {
                        ""
                    } else {
                        "  ← the file is not there"
                    }
                );
            }
            if let Some(model) = &registered.threading_model {
                println!("  Threading   {model}");
            }
            show_bus()?;
        }
    }
    Ok(())
}

/// What `watch` was told to do: `(milliseconds between readings, seconds to keep doing it)`.
///
/// Plain integers, because the failure this exists to prevent was passing `--every 1s` and being
/// ignored. A number out of range is refused rather than clamped: `--every 0` is a request to
/// poll a shared page as fast as a process can, which is a thing a person means to be told about.
#[cfg(windows)]
fn pace(args: &[String]) -> Result<(u64, Option<u64>), String> {
    let mut every = 500;
    let mut limit = None;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        let take = |what: &str| -> Result<u64, String> {
            let raw = args
                .get(index + 1)
                .ok_or_else(|| format!("`{flag}` needs {what}"))?;
            raw.parse::<u64>()
                .map_err(|_| format!("`{flag}` takes a whole number of {what}, and `{raw}` is not"))
        };
        match flag {
            "--every" => every = take("milliseconds")?,
            "--for" => limit = Some(take("seconds")?),
            // Anything else beginning with `--` is a flag this command does not have, including
            // the ones other commands here do have: `--print` means something to `install` and
            // nothing to `watch`, and silently doing the default is how a typo becomes a mystery.
            _ if flag.starts_with("--") => {
                return Err(format!("`{flag}` is not a flag `watch` has"));
            }
            _ => {}
        }
        index += if matches!(flag, "--every" | "--for") {
            2
        } else {
            1
        };
    }
    if !(50..=60_000).contains(&every) {
        return Err(format!(
            "`--every {every}` milliseconds is not a rate to poll a shared page at; between 50 \
             and 60000"
        ));
    }
    if limit == Some(0) {
        return Err(String::from(
            "`--for 0` seconds is a `watch` that watches nothing",
        ));
    }
    Ok((every, limit))
}

/// What `trace` was told to do: `(the text a line must contain, seconds to keep listening)`.
///
/// The rule is [`pace`]'s: a flag this command does not have is an error rather than a shrug. The
/// default filter is the driver's own name because the route belongs to the whole session — every
/// DLL that says anything with `OutputDebugString` lands here, which is fine for a person reading a
/// trace and hopeless for a person waiting for one line about one device.
#[cfg(windows)]
fn listening(args: &[String]) -> Result<(Option<String>, Option<u64>), String> {
    let mut needle = Some(niceazo::config::DRIVER_NAME.to_string());
    let mut limit = None;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        let take = |what: &str| -> Result<String, String> {
            args.get(index + 1)
                .cloned()
                .ok_or_else(|| format!("`{flag}` needs {what}"))
        };
        match flag {
            "--for" => {
                let raw = take("seconds")?;
                limit = Some(raw.parse::<u64>().map_err(|_| {
                    format!("`--for` takes a whole number of seconds, and `{raw}` is not")
                })?);
                index += 2;
            }
            "--grep" => {
                needle = Some(take("the text a line must contain")?);
                index += 2;
            }
            "--all" => {
                needle = None;
                index += 1;
            }
            _ if flag.starts_with("--") => {
                return Err(format!("`{flag}` is not a flag `trace` has"));
            }
            _ => index += 1,
        }
    }
    if limit == Some(0) {
        return Err(String::from(
            "`--for 0` seconds is a `trace` that traces nothing",
        ));
    }
    Ok((needle, limit))
}

/// What `log` was told to do: `(the file to read, whether to keep reading it, seconds to keep
/// reading for)`.
///
/// A bare word is the file, which is what a person typing `log C:\tmp\azo.log` means; the
/// environment variable [`niceazo::log::PATH_ENV`] is the fallback, because that is the name the
/// driver reads and the two should not be able to disagree about which file is interesting. Two
/// paths is an error: silently reading the last one would mean printing a file the caller did not
/// ask for.
#[cfg(windows)]
fn logged(args: &[String]) -> Result<(Option<String>, bool, Option<u64>), String> {
    let mut path = None;
    let mut follow = false;
    let mut limit = None;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--follow" => {
                follow = true;
                index += 1;
            }
            "--for" => {
                let raw = args
                    .get(index + 1)
                    .cloned()
                    .ok_or_else(|| String::from("`--for` needs seconds"))?;
                limit = Some(raw.parse::<u64>().map_err(|_| {
                    format!("`--for` takes a whole number of seconds, and `{raw}` is not")
                })?);
                index += 2;
            }
            _ if flag.starts_with("--") => {
                return Err(format!("`{flag}` is not a flag `log` has"));
            }
            _ => {
                if path.is_some() {
                    return Err(format!(
                        "`{flag}` is a second file: `log` reads one at a time"
                    ));
                }
                path = Some(flag.to_string());
                index += 1;
            }
        }
    }
    if limit == Some(0) {
        return Err(String::from(
            "`--for 0` seconds is a `log` that reads nothing",
        ));
    }
    if path.is_none() {
        // Trimmed, because `setx VAR ""` leaves the variable present and blank, and a blank path is
        // the same instruction as not setting it — which is also what the driver does with it.
        path = std::env::var(niceazo::log::PATH_ENV)
            .ok()
            .filter(|p| !p.trim().is_empty());
    }
    Ok((path, follow, limit))
}

/// One reading of the shared page. The page is *looked at* and never made: opening it into
/// existence is how this program used to answer "idle" for a device that was merely between
/// streams, which is the difference between a machine at rest and a machine the user is looking at
/// through the wrong window. See [`niceazo::win::section::Peek`].
#[cfg(windows)]
fn show_bus() -> Result<(), Box<dyn std::error::Error>> {
    use niceazo::bus;
    use niceazo::win::section::Peek;
    let page = match Peek::look()? {
        None => {
            // The name is per session, so this is also the answer a rack running as another
            // account or in another session produces, and the sentence has to say that rather
            // than send the reader off to look for a rack that is running perfectly well.
            println!(
                "bus     none: no process in this session has the device open. The bus is the \
                 per-session page {}, so a rack started by another account or in another session \
                 is not visible from here.",
                niceazo::config::SECTION_NAME
            );
            return Ok(());
        }
        Some(page) => page,
    };
    match bus::report(page.view()) {
        Ok(report) => {
            // The level is the reason this line is worth reading: a block count says a
            // producer is awake, and these two words say whether anything is coming through
            // and how hot. `-inf dBFS` prints as `-inf` for digital silence, which is the
            // honest form of it.
            let meter = |level: f32| format!("{:.1} dBFS", niceazo::bus::dbfs(level));
            println!(
                "bus     producer {} · {} Hz · {} frames · {} blocks · {} ms ago · {} / {}{}",
                if report.present {
                    report.producer_pid.to_string()
                } else {
                    "none".into()
                },
                report.rate,
                report.block,
                report.blocks,
                if report.age_ms == u64::MAX {
                    "never".into()
                } else {
                    report.age_ms.to_string()
                },
                meter(report.level[0]),
                meter(report.level[1]),
                if report.takeovers > 0 {
                    format!(" · {} takeovers", report.takeovers)
                } else {
                    String::new()
                }
            );
            if report.overloads > 0 {
                // Late blocks, printed apart because it is the one number a user wants to
                // watch *change*, and a counter buried at the end of a line nobody re-reads
                // is a counter nobody notices.
                println!("        {} overloads", report.overloads);
            }
            for (pid, tail, slips, silent) in &report.readers {
                // The gap between this reader's cursor and the newest frame the producer published:
                // the delay that application is living with *now*. Slips and silent frames are
                // history — they say something happened at some point since the reader attached —
                // and a reader that once caught up and then settled half a ring behind has a flat
                // history and a third of a second to spare on every note. This is the number that
                // answers "how late is my OBS", which is why it is on the line.
                let lag = report.written.saturating_sub(*tail);
                let late = if report.rate == 0 {
                    String::new()
                } else {
                    // One decimal: this line is read by eye, and a delay that needs nine digits to
                    // state is a delay nobody can act on.
                    format!(" ({:.1} ms)", lag as f64 * 1_000.0 / f64::from(report.rate))
                };
                println!(
                    "  reader {pid}: at frame {tail}, {lag} behind{late}, {slips} slips, \
                     {silent} silent"
                );
            }
            if report.readers.is_empty() {
                println!("  reader none");
            }
        }
        Err(e) => {
            // A page that exists with no header in it is not an idle machine and not a foreign
            // page either. It is a host that has the device open and has not published a block:
            // a rack between streams — its reopen drops the old stream, enumerates every ASIO
            // driver in the registry and only then opens the new one, and a `status` inside that
            // window used to print "idle" — or an application that named inputs on a machine
            // where nothing is feeding yet. Both are ordinary, both are worth saying precisely,
            // and neither is the same as a page with *somebody else's* magic, which stays an error.
            if matches!(e, bus::Error::NotOurs { magic: 0 }) {
                println!(
                    "bus     open, no header: something holds the page and nothing has published \
                     a block. That is a rack between streams — Apply and closing the stream drop \
                     its mapping, which is the only thing keeping the page alive — or an \
                     application that named inputs before anything was feeding. Run it again."
                );
            } else {
                println!("bus     {e}");
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    println!("nice-azo-ctl registers an ASIO driver, so it only does anything on Windows.");
}
