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
        "watch" => loop {
            show_bus()?;
            std::thread::sleep(std::time::Duration::from_millis(500));
        },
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

/// One reading of the shared page. Opening the mapping is how a control program sees what
/// the driver instances see; the section exists while any process holds it, and creating it
/// when nobody else does is harmless.
#[cfg(windows)]
fn show_bus() -> Result<(), Box<dyn std::error::Error>> {
    use niceazo::bus;
    use niceazo::win::section::Section;
    let mut section = Section::open_or_create()?;
    match bus::report(section.bytes()) {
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
                    "  reader {pid}: {} frames, {lag} behind{late}, {slips} slips, {silent} silent",
                    tail
                );
            }
            if report.readers.is_empty() {
                println!("  reader none");
            }
        }
        Err(e) => {
            // One error is worth translating, because `status` meets it on every machine
            // where the device has never been opened: the mapping exists — this program
            // just made it to look at it — and nothing has written a header into it yet.
            // "not a nice-azo bus" is true of that page and useless as an answer, and it is
            // not the same as a page with *somebody else's* magic, which stays an error.
            if matches!(e, bus::Error::NotOurs { magic: 0 }) {
                println!("bus     idle: no application has opened the device yet");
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
