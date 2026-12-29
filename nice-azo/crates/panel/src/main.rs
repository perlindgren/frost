//! The device's control panel: what a host's "Control Panel" button starts, and what a person
//! double-clicks when they want to know what is actually installed.
//!
//! Four questions, in the order they get asked:
//!
//! * **Which artifact is this?** The file a host will load, from the registration; the file that
//!   launched this panel, from the DLL that answered `controlPanel`; the size, age and SHA-256 of
//!   each. Two hashes that disagree is the answer to "why did my change not take effect", and
//!   nothing else on this screen answers it.
//! * **What is it doing?** The bus, live: who produces, at what rate and block size, how far the
//!   readers are behind, who slipped, how loud the last block was. Read by looking at the page
//!   ([`niceazo::win::section::Peek`]), never by creating it, so opening a panel cannot change what
//!   the panel is showing.
//! * **Who has it open?** Every process with the DLL mapped ([`hosts`]) - the reading that finds a
//!   host the bus has never heard of, one that was refused or never got past `init` - beside the
//!   count of processes the walk was not allowed to read.
//! * **What will the next host be offered?** The two numbers in [`niceazo::settings`], editable,
//!   next to the numbers a running host was actually given, because those two are allowed to differ
//!   and a panel that showed only one of them would be lying about a live device.
//!
//! `--once` prints the whole reading as text and exits without touching the GPU, which is what makes
//! every number on this screen assertable from a test rather than only visible in a screenshot;
//! `--out <file>` writes it there instead, for a process with no console to inherit. `--module
//! <name>` points the mapping walk at some other DLL.

// The workspace's convention: a crate denies `unsafe`, and the code that must have it says so at
// its own door with the reason (`nice-azo/src/lib.rs:64-68` is the precedent). Here that is
// `hosts::imp` and [`attach_parent_console`], both of which are one shape - a handle plus a
// fixed-size API buffer plus the size passed next to the buffer it sizes.
#![deny(unsafe_code)]
// A GUI subsystem, because this program is started by a button in a host's properties, and a black
// console window appearing beside it says "driver tool" in exactly the tone this one is trying not
// to have. `nice-rack/crates/standalone/src/main.rs:5-17` records the same reasoning and the same
// cost: double-clicked, a panic has nowhere to be read. `--once` still works when typed, because of
// [`attach_parent_console`], and still works when nothing is attached because of `--out`.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod hash;
mod hosts;

use niceazo::bus::{self, Report};
use niceazo::settings::{Origin, Settings};
use niceazo::win::section::Peek;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The font, embedded rather than opened from disk: this program gets double-clicked from Explorer
/// and started by a driver whose working directory is nobody's guess, and a panel that cannot find
/// its font is a panel that will not start. Same face as `examples/widgets.rs:53`, for the same
/// reason a terminal program picks a monospace: two readings of the same field should be the same
/// width, and the columns of a table should line up without a layout engine.
const FONT: &[u8] = include_bytes!("../../../../assets/fonts/FiraCode-VariableFont_wght.ttf");

/// The module the mapping walk looks for unless `--module` names another.
const DRIVER: &str = "niceazo.dll";

/// Fira Code's advance, in ems. Read out of the font file rather than remembered from a table:
/// `hhea.numberOfHMetrics` is 1837, `head.unitsPerEm` is 2000, and the first twelve entries of
/// `hmtx` are all 1200 - which is what makes it a monospace, and what makes this number exact
/// rather than approximate for any run of characters drawn at `UiStyle::font_size`.
const ADVANCE_EM: f32 = 1200.0 / 2000.0;

/// The window. Sized for four panels of [`PANEL_W`] in two columns and two rows, on the assumption
/// that a person who opens this has a second window they are comparing it with. Frost's user space
/// is the window's logical pixels (`Canvas::size`), so these are also the coordinates the panels
/// below are laid out in.
const WINDOW: [u32; 2] = [1200, 900];

/// The width of every panel. Equal widths are what let the two columns read as a table of readings
/// rather than as four separate boxes.
const PANEL_W: f32 = 580.0;

/// The gap left between a panel's plate and the title bar of the one below it, and the same at the
/// window's edges. One constant so the layout has one knob.
const GAP: f32 = 14.0;

/// One row of the widget layer: `UiStyle`'s `row_h` plus its `row_gap`, the two defaults this panel
/// leaves alone. Hardcoded rather than read because `Ui::style` is a plain field and a panel should
/// not be reading the engine's metrics to know how tall a line is - but if the style's row ever
/// changes, this is the line that has to change with it.
const ROW: f32 = 28.0 + 6.0;

/// The live half of the screen: how often to look at the bus and the settings. Twice a second is
/// fast enough to watch a counter move, and both readings are a page of memory and two registry
/// values.
const LIVE_SECONDS: f32 = 0.5;

/// How often to re-hash the artifacts. A build directory changes when a build happens, which is not
/// every half second, and hashing a few hundred kilobytes at two hertz would be the panel's entire
/// cost for no additional truth.
const IDENTITY_SECONDS: f32 = 5.0;

/// How often to walk every process on the machine. This is the expensive reading - a handle and a
/// module list per process - and "who has it open" changes on the timescale of a person closing a
/// window, not of a frame.
const HOSTS_SECONDS: f32 = 2.0;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let asked = argument(&args, "--dll").map(PathBuf::from);
    let module = argument(&args, "--module").unwrap_or_else(|| DRIVER.to_string());

    if args.iter().any(|arg| arg == "--once") {
        // A GUI-subsystem image has no console of its own, so the text mode - the one a leg runs,
        // and the one worth typing over a Remote Desktop session - would print into nowhere when a
        // person typed it in a terminal. Attaching to the parent's console is what a GUI program
        // launched from a shell does about that; from Explorer it fails, and there is nothing to
        // print to anyway.
        attach_parent_console();
        let text = reading(&module, Identity::gather(asked.as_deref(), &module));
        match argument(&args, "--out") {
            // `--out` exists because the reading is worth having as a file: to attach to a bug
            // report, to diff against the one taken before the rebuild, and to capture from a
            // process a scheduler or a host started with no console to inherit. It is also the only
            // way to see what this program says when something other than the shell that built it
            // runs it - which is how the process list below was checked.
            Some(path) => {
                std::fs::write(&path, text).map_err(|error| format!("--out {}: {error}", path))?
            }
            None => print!("{text}"),
        }
        return Ok(());
    }

    // The same boundary every standalone application here draws: the graphics API is a property of
    // the process, and this process is the one that has to decide it.
    frost::pin_gpu_backend();
    let ui = frost::Ui::from_bytes(FONT)?;
    // Gathered before the window exists, so the first frame has something true to draw rather than
    // an empty panel waiting for a clock to fire.
    let identity = Identity::gather(asked.as_deref(), &module);
    let live = Live::gather();
    let drafts = Drafts {
        rate: live.settings.rate,
        frames: live.settings.frames,
    };
    frost::run_configured(
        frost::Scene {
            root: frost::SceneNode {
                shape: Some(frost::Shape::Background {
                    color: frost::Color {
                        r: 0.07,
                        g: 0.08,
                        b: 0.1,
                        a: 1.0,
                    },
                }),
                ..Default::default()
            },
            ..Default::default()
        },
        Screen {
            ui,
            asked,
            module: module.clone(),
            identity,
            live,
            hosts: hosts::walk(&module),
            clocks: [0.0; 3],
            drafts,
            note: String::new(),
            titled: false,
        },
        frost::Config {
            window_size: Some(WINDOW),
            ..Default::default()
        },
    )
}

/// The value of `--name <value>`, when the caller passed one.
fn argument(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|at| args.get(at + 1))
        .cloned()
}

/// Brings back the console of whatever started this process. See the call site: it exists so the
/// text mode works when a person types it, which `windows_subsystem = "windows"` would otherwise
/// take away.
#[cfg(windows)]
#[allow(unsafe_code)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // The failure - no parent console, or already attached - needs no comment beyond that one: it
    // means there is nowhere to print, which is the state the call was trying to fix.
    let _ = unsafe {
        // SAFETY: `AttachConsole` borrows nothing of this process's memory; it re-points the
        // standard handles at the parent's console or leaves them alone. Nothing here outlives the
        // call, and no other thread is reading the standard streams this early in `main`.
        AttachConsole(ATTACH_PARENT_PROCESS)
    };
}

#[cfg(not(windows))]
fn attach_parent_console() {}

/// One file on disk, as far as this program can read it.
struct Artifact {
    /// What this file is, in the words printed before it.
    role: &'static str,
    path: String,
    /// Size, age and hash, or why there is none.
    detail: String,
    /// The digest alone, for the comparison.
    digest: Option<String>,
}

/// The artifact half of the screen: the files, and the one comparison between them.
struct Identity {
    artifacts: Vec<Artifact>,
    verdict: String,
    registered: Option<String>,
    asked: Option<String>,
}

impl Identity {
    fn gather(asked: Option<&Path>, module: &str) -> Self {
        let registered = niceazo::win::register::status().unwrap_or_default();
        let installed = registered
            .server
            .clone()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);

        let mut artifacts = Vec::new();
        if let Some(path) = asked {
            artifacts.push(artifact("opened by", path));
        }
        if let Some(path) = &installed {
            artifacts.push(artifact("registered", path));
        }
        // The device beside this executable, if it is neither of the two above: a build directory's
        // own pair, which is what a developer is usually standing next to, and the file that an
        // unregistered host will never find.
        let sibling = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(module)));
        if let Some(path) = sibling {
            let shown = path.display().to_string();
            if !artifacts
                .iter()
                .any(|seen| seen.path.eq_ignore_ascii_case(&shown))
            {
                artifacts.push(artifact("beside this", &path));
            }
        }

        // The one comparison a person actually needs. A host loads what the CLSID names, so if the
        // file that launched this panel is not that file, this panel is describing a driver nobody
        // will load - which is exactly how a build directory ends up in an argument with a
        // registration made by an installer.
        let digest_of = |role: &str| {
            artifacts
                .iter()
                .find(|seen| seen.role == role)
                .and_then(|seen| seen.digest.as_deref())
        };
        let mine = digest_of("opened by");
        let theirs = digest_of("registered");
        let verdict = match (mine, theirs) {
            (Some(mine), Some(theirs)) if mine == theirs => {
                "MATCH: the host that opened this panel loaded the registered device, and the \
                 registered device is these bytes."
                    .to_string()
            }
            (Some(_), Some(_)) => {
                "MISMATCH: the registered device is NOT the DLL that opened this panel. A host \
                 choosing the device will load other bytes than these."
                    .to_string()
            }
            (None, Some(_)) => "not opened by a driver, so the registration cannot be compared \
                 against anything. The host's own Control Panel button opens the panel that can \
                 answer that."
                .to_string(),
            (Some(_), None) => {
                "the device is not registered: no host will find it in a list of ASIO devices."
                    .to_string()
            }
            (None, None) => "nothing readable to compare.".to_string(),
        };

        // Spelled out, not `{:?}`: `Some("Nice Azo")` is a Rust value's shape, and a person reading
        // this in a window is not reading Rust.
        let registered = registered.asio_key.then(|| {
            let name = registered
                .description
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "(no description)".to_string());
            match registered.threading_model.filter(|text| !text.is_empty()) {
                Some(model) => format!("\"{name}\", threading model {model}"),
                None => format!("\"{name}\", no threading model value"),
            }
        });

        Identity {
            artifacts,
            verdict,
            registered,
            asked: asked.map(|path| path.display().to_string()),
        }
    }

    /// The panel's lines: the registration, then each file as a pair of lines - what it is and
    /// where, then its size, age and hash - then the verdict.
    fn lines(&self) -> Vec<String> {
        let mut out = vec![match &self.registered {
            Some(text) => format!("in HKLM\\SOFTWARE\\ASIO as {text}"),
            None => "NOT in HKLM\\SOFTWARE\\ASIO".to_string(),
        }];
        out.push(match &self.asked {
            Some(path) => format!("this panel was opened by a driver: {path}"),
            None => {
                "this panel was opened by hand, not by a host's Control Panel button".to_string()
            }
        });
        for artifact in &self.artifacts {
            out.push(format!("{}: {}", artifact.role, artifact.path));
            out.push(format!("    {}", artifact.detail));
        }
        out.push(self.verdict.clone());
        out
    }
}

/// One file, sized and hashed, or explained.
fn artifact(role: &'static str, path: &Path) -> Artifact {
    let shown = path.display().to_string();
    let Ok(meta) = std::fs::metadata(path) else {
        return Artifact {
            role,
            path: shown,
            detail: "not there, or not readable".to_string(),
            digest: None,
        };
    };
    let age = meta
        .modified()
        .ok()
        .and_then(|when| SystemTime::now().duration_since(when).ok())
        .map(|ago| ago.as_secs());
    let digest = std::fs::read(path).ok().map(|bytes| hash::hex(&bytes));
    Artifact {
        role,
        path: shown,
        detail: format!(
            "{} bytes, built {}, sha256 {}",
            meta.len(),
            age.map_or("?".to_string(), hosts::human_duration),
            digest
                .as_deref()
                .map(|hex| &hex[..16])
                .map(str::to_string)
                .unwrap_or_else(|| "unreadable".to_string())
        ),
        digest,
    }
}

/// The live half: what the bus says, and what the next host will be offered.
struct Live {
    settings: Settings,
    bus: Option<Report>,
    bus_note: String,
    view_bytes: usize,
}

/// The live page, read where it actually lives.
///
/// `bus::Region` requires 64-byte alignment, and that requirement is what makes its counters safe to
/// read while a producer is writing them. Only the mapping itself satisfies it: a `Vec<u8>` copy of
/// the same bytes is aligned exactly as far as the allocator cares, which is not a rule but a coin
/// toss. This line used to copy, and on a machine with a producer running the coin came down the
/// wrong way and the panel told a person with real audio on the bus that the page `is not a bus: the
/// section is not 64-byte aligned`.
///
/// Returns what the page said, the sentence to print when it said nothing usable, and how many bytes
/// the view covers. `Peek` looks at an existing section and never makes one, so opening a panel still
/// cannot change the thing it is reporting on.
fn read_page() -> (Option<bus::Report>, String, usize) {
    match Peek::look() {
        Ok(Some(peek)) => {
            let view = peek.mapped();
            match bus::report(peek.view()) {
                Ok(report) => (Some(report), String::new(), view),
                Err(error) => (
                    None,
                    format!("there is a page under the device's name and it is not a bus: {error}"),
                    view,
                ),
            }
        }
        Ok(None) => (
            None,
            "no page: nothing is producing. A host that opened now would be handed silence."
                .to_string(),
            0,
        ),
        Err(error) => (None, error, 0),
    }
}

impl Live {
    fn gather() -> Self {
        let (bus, bus_note, view_bytes) = read_page();
        Live {
            settings: Settings::read(),
            bus,
            bus_note,
            view_bytes,
        }
    }

    /// The rate and block size the *running* producer was given, which is a different fact from the
    /// two numbers the next host will be offered. `None` when nothing is running, because then there
    /// is no such fact - not a zero.
    fn in_use(&self) -> Option<(u32, u32)> {
        self.bus
            .as_ref()
            .filter(|report| report.producer_pid != 0)
            .map(|report| (report.rate, report.block))
    }

    /// The live panel's lines.
    fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.bus {
            Some(report) => {
                out.push(bus_line(report, self.view_bytes));
                if report.readers.is_empty() {
                    out.push("no reader has opened the device".to_string());
                }
                for reader in &report.readers {
                    out.push(reader_line(report, reader));
                }
            }
            None => out.push(self.bus_note.clone()),
        }
        out
    }

    /// The lines under the settings' buttons: the two things a person is most likely trying to
    /// reconcile, in the number of sentences that takes.
    fn reconciliation(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.in_use() {
            Some((rate, block)) => {
                out.push(format!(
                    "a producer is running: {rate} Hz, block {block} frames, chosen when it opened."
                ));
                if rate == self.settings.rate && block == self.settings.frames {
                    out.push("it agrees with the choice below.".to_string());
                } else {
                    out.push(
                        "that producer keeps it. The device reads its settings when a host opens \
                         it and never while one is running, which is deliberate: a panel that \
                         could retune a live stream would be a panel that can break one."
                            .to_string(),
                    );
                }
            }
            None => out.push(
                "nothing is running, so every number below is a choice, not a fact about a live \
                 stream."
                    .to_string(),
            ),
        }
        for problem in &self.settings.problems {
            out.push(format!("about the saved settings: {problem}"));
        }
        out
    }
}

/// The three readings, formatted. `--once` prints this and the window draws the same values, so the
/// text mode is a view of the panel rather than a second implementation of it. The DLL that opened
/// this panel is not a parameter: `Identity` carries it, because the file and the verdict about it
/// belong to the same reading.
fn reading(module: &str, identity: Identity) -> String {
    let live = Live::gather();
    let walk = hosts::walk(module);
    let mut out = String::new();
    out.push_str(&format!("nice-azo-panel, pid {}\n", std::process::id()));
    for line in identity.lines() {
        out.push_str(&format!("{:<16}{line}\n", "device:"));
    }
    out.push_str(&format!(
        "{:<16}{}\n",
        "next host gets",
        settings_line(&live.settings)
    ));
    match &live.bus {
        Some(report) => {
            out.push_str(&format!(
                "{:<16}{}\n",
                "bus:",
                bus_line(report, live.view_bytes)
            ));
            if report.readers.is_empty() {
                out.push_str(&format!("{:<16}none\n", "reader:"));
            }
            for reader in &report.readers {
                out.push_str(&format!(
                    "{:<16}{}\n",
                    "reader:",
                    reader_line(report, reader)
                ));
            }
        }
        None => out.push_str(&format!("{:<16}{}\n", "bus:", live.bus_note)),
    }
    for line in walk.lines() {
        out.push_str(&format!("{:<16}{line}\n", "mapping:"));
    }
    out
}

/// The two numbers, in the one line both views print.
fn settings_line(settings: &Settings) -> String {
    let origin = match settings.origin {
        Origin::Defaults => "the built-in defaults",
        Origin::Registry => "chosen in the panel",
    };
    format!(
        "{} Hz, {} frames - {origin}, saved in HKCU\\{}",
        settings.rate,
        settings.frames,
        niceazo::settings::REG_KEY
    )
}

/// The producer's line.
fn bus_line(report: &Report, view_bytes: usize) -> String {
    format!(
        "producer pid {:>6}, {} Hz, block {} frames, {} blocks written, {:.0} ms old, epoch {}, \
         takeovers {}, overloads {}, level {}/{} dBFS in a {} byte view",
        report.producer_pid,
        report.rate,
        report.block,
        report.blocks,
        report.age_ms,
        report.epoch,
        report.takeovers,
        report.overloads,
        db(report.level[0]),
        db(report.level[1]),
        view_bytes,
    )
}

/// One reader's line: how far behind, and whether it has ever been handed silence.
fn reader_line(report: &Report, reader: &(u32, u64, u64, u64)) -> String {
    let (pid, tail, slips, silent) = *reader;
    format!(
        "pid {:>6}, read {} frames, {} behind, {} slips, {} silent reads",
        pid,
        tail,
        report.written.saturating_sub(tail),
        slips,
        silent
    )
}

/// A linear peak as the dBFS both views print, so the window and the text cannot disagree about
/// what a level means.
fn db(level: f32) -> String {
    format!("{:>6.1}", bus::dbfs(level))
}

/// What the buttons have selected. Deliberately not the saved values: the panel shows the two
/// apart, because a click that instantly retuned a device a host was about to open would be a click
/// with a side effect nobody asked for.
#[derive(Default)]
struct Drafts {
    rate: u32,
    frames: u32,
}

/// The application: three clocks, three readings, one immediate-mode screen drawn from them.
struct Screen {
    ui: frost::Ui,
    /// The DLL whose `controlPanel` started this process, when a driver did.
    asked: Option<PathBuf>,
    module: String,
    identity: Identity,
    live: Live,
    hosts: hosts::Walk,
    /// When each reading was last taken, in the application's own seconds: identity, live, hosts.
    clocks: [f32; 3],
    drafts: Drafts,
    note: String,
    titled: bool,
}

impl frost::Process for Screen {
    fn process(&mut self, ctx: &mut frost::Context, dt: f32) {
        // The three readings have three costs and three timescales, so they have three clocks. All
        // three advance by the same `dt` and reset when they fire, so "time since this was read" is
        // exactly what each interval means, and a stalled frame delays the readings together
        // instead of letting one catch up on the stall.
        self.clocks = [
            self.clocks[0] + dt,
            self.clocks[1] + dt,
            self.clocks[2] + dt,
        ];
        if self.clocks[0] >= IDENTITY_SECONDS {
            self.clocks[0] = 0.0;
            self.identity = Identity::gather(self.asked.as_deref(), &self.module);
        }
        if self.clocks[1] >= LIVE_SECONDS {
            self.clocks[1] = 0.0;
            self.live = Live::gather();
        }
        if self.clocks[2] >= HOSTS_SECONDS {
            self.clocks[2] = 0.0;
            self.hosts = hosts::walk(&self.module);
        }

        if !self.titled {
            // The engine names every window it makes `frost` (`src/backend/windowing.rs:78`) and
            // `Config` has no title field; `Context::window` is the engine's own way back to the
            // window, so the application that knows what it is can say so. Once, because
            // `set_title` every frame is a window-manager message per frame.
            if let Some(window) = ctx.window() {
                window.set_title("Nice Azo - the device's control panel");
                self.titled = true;
            }
        }

        let Self {
            ui,
            identity,
            live,
            hosts,
            drafts,
            note,
            ..
        } = self;

        ui.begin(ctx);
        let (w, h) = ctx.size();
        let capacity = fits(PANEL_W, ui.style.font_size, ui.style.pad);
        let left = -w / 2.0 + PANEL_W / 2.0 + GAP;
        let right = w / 2.0 - PANEL_W / 2.0 - GAP;
        let top = h / 2.0 - GAP;

        // What each panel will draw, decided before any of it is drawn. The reason is the stack:
        // `Ui::panel` sizes a plate from the rows its content declared and paints the plate at
        // *last* frame's height, and its content is laid out from the plate's top edge - so a panel
        // placed under another by reading `Ui::panel_rect` sits one row too high, and the row that
        // overruns is drawn where the panel below paints its title bar. Measuring the content here,
        // from the same wrapped pieces the panels will draw, makes the second row's position a fact
        // rather than a guess that converges late.
        let installed = wrap_all(&identity.lines(), capacity);
        let mapping = wrap_all(&hosts.lines(), capacity);
        let running = wrap_all(&live.lines(), capacity);
        let mut situation = wrap_all(&live.reconciliation(), capacity);
        let rate_rows = 1;
        // The block sizes go three to a row beside their label, which is what the column count in
        // the table below has to agree with.
        const PER_ROW: usize = 3;
        let block_rows = niceazo::config::CHOICES.len().div_ceil(PER_ROW);
        let note_rows = if note.is_empty() {
            0
        } else {
            wrap_all(
                &note.lines().map(str::to_string).collect::<Vec<_>>(),
                capacity,
            )
            .len()
        };

        let installed_h = plate_h(installed.len() + 1, 0.0);
        let mapping_h = plate_h(mapping.len() + 1, 0.0);
        // 8 px above the rate row, 6 above the block rows, 10 above the two buttons, 6 above the
        // note: the same `ui.space` calls the closure below makes, counted here.
        let settings_h = plate_h(
            situation.len() + rate_rows + block_rows + 1 + note_rows + 1,
            8.0 + 6.0 + 10.0 + if note_rows > 0 { 6.0 } else { 0.0 },
        );
        // And the one layout failure worth telling someone about: a window dragged short, or a
        // reading that grew, puts the settings panel's buttons under the edge of the window. Saying
        // so is the whole remedy - a panel can be folded or dragged, and the window can be grown.
        let shortest = (top - installed_h - GAP - plate_h(running.len() + 1, 0.0))
            .min(top - mapping_h - GAP - settings_h);
        if shortest < -h / 2.0 {
            situation.push(format!(
                "This window is {} px too short to show everything: grow it, or click a panel's \
                 title bar to fold it.",
                (-h / 2.0 - shortest) as i32
            ));
        }

        let panel = |ui: &mut frost::Ui, ctx: &mut frost::Context, title, at, lines: &[String]| {
            ui.panel(ctx, title, at, PANEL_W, |ui, ctx| {
                // One left-aligned column, because `Ui::label` centres whatever is not inside a
                // table column, and centred readings cannot be scanned down a page.
                ui.table(
                    ctx,
                    "lines",
                    &[frost::Col::stretch(1.0, frost::Align::Left)],
                    |ui, ctx| {
                        for line in lines {
                            ui.label(ctx, line);
                        }
                    },
                );
                // One row of slack, matching the `+ 1` in the height above: a reading that gains a
                // line when the next sample arrives grows into this row instead of into the panel
                // below it.
                ui.space(ROW);
            });
        };

        panel(ui, ctx, "What is installed", [left, top], &installed);
        panel(
            ui,
            ctx,
            "Right now",
            [left, top - installed_h - GAP],
            &running,
        );
        panel(ui, ctx, "Who has it open", [right, top], &mapping);

        // The settings panel is the only one with controls, so it is written out rather than run
        // through the closure above: the readings become labels, and the choices become buttons in
        // stretch columns, which is how the engine divides a panel's width between widgets that
        // have to stay in line with each other.
        let current = (live.settings.rate, live.settings.frames);
        ui.panel(
            ctx,
            "What the next host gets",
            [right, top - mapping_h - GAP],
            PANEL_W,
            |ui, ctx| {
                // The same one-left-column device as the readings above, so nothing in this window
                // is centred: the eye reads a settings page down a left edge.
                ui.table(
                    ctx,
                    "situation",
                    &[frost::Col::stretch(1.0, frost::Align::Left)],
                    |ui, ctx| {
                        for line in &situation {
                            ui.label(ctx, line);
                        }
                    },
                );
                ui.space(8.0);
                ui.table(
                    ctx,
                    "rates",
                    &[
                        frost::Col::stretch(2.0, frost::Align::Left),
                        frost::Col::stretch(1.0, frost::Align::Center),
                        frost::Col::stretch(1.0, frost::Align::Center),
                        frost::Col::stretch(1.0, frost::Align::Center),
                    ],
                    |ui, ctx| {
                        ui.label(ctx, "sample rate");
                        for hz in niceazo::config::RATES {
                            if ui.button(ctx, &choice(drafts.rate, hz, &format!("{hz} Hz"))) {
                                drafts.rate = hz;
                            }
                        }
                    },
                );
                ui.space(6.0);
                ui.table(
                    ctx,
                    "blocks",
                    &[
                        frost::Col::stretch(2.0, frost::Align::Left),
                        frost::Col::stretch(1.0, frost::Align::Center),
                        frost::Col::stretch(1.0, frost::Align::Center),
                        frost::Col::stretch(1.0, frost::Align::Center),
                        frost::Col::stretch(1.0, frost::Align::Center),
                    ],
                    |ui, ctx| {
                        ui.label(ctx, "block, frames");
                        for frames in niceazo::config::CHOICES {
                            if ui.button(ctx, &choice(drafts.frames, frames, &format!("{frames}")))
                            {
                                drafts.frames = frames;
                            }
                        }
                    },
                );
                ui.space(10.0);
                let changed = (drafts.rate, drafts.frames) != current;
                let save_label = if changed {
                    format!("save {} Hz and {} frames", drafts.rate, drafts.frames)
                } else {
                    "save - these are already the saved values".to_string()
                };
                ui.table(
                ctx,
                "write",
                &[
                    frost::Col::stretch(2.0, frost::Align::Center),
                    frost::Col::stretch(1.0, frost::Align::Center),
                ],
                |ui, ctx| {
                    if ui.button(ctx, &save_label) && changed {
                        *note = match niceazo::settings::write(drafts.rate, drafts.frames) {
                            Ok(()) => format!(
                                "Saved. A host that is already open keeps what it was given; the \
                                 next one that opens this device gets {} Hz and {} frames.",
                                drafts.rate, drafts.frames
                            ),
                            Err(why) => format!("Not saved: {why}"),
                        };
                    }
                    if ui.button(ctx, "back to the defaults") {
                        *note = match niceazo::settings::clear() {
                            Ok(()) => "Cleared: the device is back on its built-in numbers, and \
                             this panel will say so within two seconds."
                                .to_string(),
                            Err(why) => format!("Not cleared: {why}"),
                        };
                    }
                },
            );
                if !note.is_empty() {
                    ui.space(6.0);
                    ui.table(
                        ctx,
                        "after",
                        &[frost::Col::stretch(1.0, frost::Align::Left)],
                        |ui, ctx| {
                            for line in note.lines() {
                                ui.readout(ctx, line);
                            }
                        },
                    );
                }
                ui.space(ROW);
            },
        );
    }
}

/// Every piece every line wraps into, in order: the exact rows a panel will draw, which is what the
/// height above is counted from.
fn wrap_all(lines: &[String], width: usize) -> Vec<String> {
    lines
        .iter()
        .flat_map(|line| wrap(line, width).into_iter().map(str::to_string))
        .collect()
}

/// How tall a panel's plate is when its body holds `rows` widget rows plus `extra` pixels of
/// deliberate spacing: the title bar, the style's padding above and below, and the rows at the
/// style's pitch. These are `UiStyle`'s defaults rather than the live style, for the same reason
/// [`ROW`] is: a control panel that read the engine's metrics to place itself would be a control
/// panel that moves when the engine's defaults do, and this one would rather be wrong in a way you
/// can see and fix in one line.
fn plate_h(rows: usize, extra: f32) -> f32 {
    28.0 + 2.0 * 12.0 + rows as f32 * ROW + extra
}

/// A button's label for one of several mutually exclusive choices: the selected one gets brackets,
/// because `Ui::button` has no pressed-but-not-held state to borrow and a panel this plain should
/// say which one it means in the text.
fn choice(chosen: u32, this: u32, label: &str) -> String {
    if chosen == this {
        format!("[{label}]")
    } else {
        label.to_string()
    }
}

/// How many characters of the embedded font fit inside a panel `width` wide: the panel's own inner
/// width, divided by the font's advance at the style's size. Both numbers come from the style rather
/// than from memory, so changing `UiStyle` moves the wrap with it.
fn fits(width: f32, font_size: f32, pad: f32) -> usize {
    let per = (font_size * ADVANCE_EM).max(1.0);
    (((width - 2.0 * pad) / per).floor() as usize).max(8)
}

/// A long line into pieces a panel of `width` characters can show. Build paths are the usual
/// culprit - a target directory under a user profile is longer than any panel - and a label that
/// runs off the plate says less than one that stops short.
fn wrap(line: &str, width: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    loop {
        // The byte index just past the `width`th character, so a cut never lands inside one.
        let edge = rest
            .char_indices()
            .nth(width)
            .map(|(at, _)| at)
            .unwrap_or(rest.len());
        if edge == 0 {
            break;
        }
        if edge >= rest.len() {
            // Everything left fits, which is the common case: a panel's worth of short readings
            // should come back as themselves, cut into nothing.
            out.push(rest);
            break;
        }
        // A separator near the edge makes the break readable: a path that ends at a `\` still reads
        // as a path, and one cut in the middle of a word does not.
        let cut = rest[..edge]
            .rfind(['\\', '/', ' '])
            .map(|at| at + 1)
            .filter(|at| *at > 0)
            .unwrap_or(edge);
        out.push(&rest[..cut]);
        rest = &rest[cut..];
        if rest.is_empty() {
            break;
        }
    }
    // No "push whatever is left" here: every path above either pushes `rest` (the case that fits)
    // or consumes it to nothing, so a tail push would duplicate the last piece of every line.
    if out.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{ADVANCE_EM, choice, fits, wrap};

    #[test]
    fn a_short_line_is_one_piece_and_a_long_one_is_not() {
        assert_eq!(
            wrap("no reader has opened the device", 55),
            vec!["no reader has opened the device"]
        );
        let path = r"C:\Users\Per Lindgren\Documents\rust\tmp\frost\target\release\niceazo.dll";
        let pieces = wrap(path, 55);
        assert!(pieces.len() > 1, "{pieces:?}");
        assert_eq!(
            pieces.concat(),
            path,
            "wrapping must not lose a character of a path"
        );
        assert!(
            pieces.iter().all(|piece| piece.chars().count() <= 55),
            "{pieces:?}"
        );
        // The break should land on a separator, which is the difference between a path that can be
        // retyped from a screenshot and one that cannot.
        assert!(
            pieces[0].ends_with(['\\', '/', ' ']),
            "first piece ends mid-word: {:?}",
            pieces[0]
        );
    }

    /// A run with no separator inside the window has to be cut somewhere, and a cut inside a
    /// character would corrupt the text rather than merely break the line.
    #[test]
    fn a_cut_is_always_on_a_character_boundary() {
        let line = "é".repeat(40);
        let pieces = wrap(&line, 7);
        assert_eq!(pieces.concat(), line);
        assert!(pieces.iter().all(|piece| piece.chars().count() <= 7));
    }

    #[test]
    fn an_empty_line_is_still_printable() {
        assert_eq!(wrap("", 20), vec![""]);
    }

    /// The capacity is a measurement of the font, not a guess: 1200 units of a 2000-unit em at the
    /// style's 15 pixels is 9 px per character, so a 580 px panel with 12 px of padding on each side
    /// holds 61. The number was wrong once, at 62 against a 520 px panel, and the panels overflowed
    /// by exactly the amount this function now accounts for.
    #[test]
    fn a_panels_width_turns_into_a_character_count() {
        assert_eq!(ADVANCE_EM, 0.6);
        assert_eq!(fits(580.0, 15.0, 12.0), 61);
        assert_eq!(fits(520.0, 15.0, 12.0), 55);
        assert!(
            fits(10.0, 15.0, 12.0) >= 8,
            "never zero: a line of nothing is not a layout"
        );
    }

    #[test]
    fn the_selected_choice_is_the_one_in_brackets() {
        assert_eq!(choice(48_000, 48_000, "48000 Hz"), "[48000 Hz]");
        assert_eq!(choice(48_000, 96_000, "96000 Hz"), "96000 Hz");
    }

    /// The page must be read at the mapping's own address. `bus::Region` requires 64-byte alignment —
    /// that is what makes its counters safe to read while a producer writes them — and a `Vec<u8>`
    /// copy of the same bytes satisfies that only as far as the allocator cares. Which is how a panel
    /// came to print `the section is not 64-byte aligned` beside a producer that was publishing 3 400
    /// blocks a minute and being read correctly by `ctl watch` in the same second. A bug like that
    /// cannot be caught by testing the copy, so this maps the real name and reads it back.
    #[test]
    fn the_live_page_is_read_at_the_mapping_and_not_at_a_copy_of_it() {
        let section = niceazo::win::section::Section::open_or_create()
            .expect("this test may make the page: it is the same name the device uses");
        let _ = section.bus();
        let (report, note, view) = super::read_page();
        assert!(
            view > 0,
            "`Peek` found no page although this test has it mapped"
        );
        assert!(
            !note.contains("aligned"),
            "the panel turned away a page over its alignment, which means it is reading a copy of \
             it rather than the mapping: {note}"
        );
        if report.is_none() {
            // A header nobody has claimed yet says `magic 0`, and that is an honest answer rather
            // than a bug — but it must be the *only* kind of answer this call is allowed to give.
            assert!(
                note.contains("not a bus"),
                "a page this test mapped produced neither a report nor a sentence about it: {note}"
            );
        }
    }
}
