//! Main model/cabinet view and standalone audio configuration.
use crate::NamSharedState;
#[cfg(feature = "standalone")]
use crate::settings::Settings;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};
#[cfg(windows)]
use std::future::Future;
use std::path::PathBuf;
#[cfg(windows)]
use std::pin::Pin;
use std::sync::{Arc, atomic::Ordering};
#[cfg(windows)]
use std::task::{Poll, Waker};

/// A file pick that is still going: `rfd`'s dialog is on a thread of its own,
/// and the choice arrives through this future (`pick_file` explains why the
/// dialog goes there). The frame loop polls it, so nothing waits on it.
#[cfg(windows)]
type FilePick = Pin<Box<dyn Future<Output = Option<rfd::FileHandle>>>>;
/// Which of the two dialogs a pending pick came from, so the answer goes where
/// the button that opened it meant it to go.
#[cfg(windows)]
#[derive(Clone, Copy)]
enum Pick {
    Model,
    Cabinet,
}

/// What the model picker offers, and the cabinet picker: one engine on every
/// platform reads both `.nam` and the binary `.namb` container, so there is
/// nothing left to filter out for one target — `Chain::load` refuses what it
/// cannot run whatever the dialog was talked into returning.
const MODEL_FILTERS: &[&str] = &["nam", "namb"];
const CABINET_FILTERS: &[&str] = &["wav"];

/// The heaviest cut of the main view's font, which is the heaviest it has. The
/// embedded `FiraCode-VariableFont_wght.ttf` carries one variation axis, `wght`,
/// spanning 300 to 700 with a default of 300 — those are the file's own `fvar`
/// numbers — so 700 is as black as this font gets and a larger figure would ask
/// for the same pixels. The number moves a glyph only because that axis exists:
/// handed a static face, such as the icon font below, it is ignored outright.
const TEXT_WEIGHT: f32 = 700.0;

/// How far from each side of the window a line may reach before it is shortened.
/// The drawing unit is one logical pixel of the window and the origin is its
/// centre, so a line has the window's width minus twice this to live in.
const EDGE_INSET: f32 = 24.0;

/// What stands where the middle of a shortened line used to be.
const ELLIPSIS: char = '…';

/// The most characters of `chars` that `build` can turn into something `measure`
/// still calls no wider than `available`, between zero and the whole of `chars`.
/// Bisected, so a long line costs a handful of measurements rather than one for
/// each character it holds.
fn longest_fit(
    measure: &impl Fn(&str) -> f32,
    chars: &[char],
    available: f32,
    build: &impl Fn(usize) -> String,
) -> usize {
    let (mut keep, mut limit) = (0usize, chars.len());
    while keep < limit {
        let middle = keep + (limit - keep).div_ceil(2);
        if measure(&build(middle)) <= available {
            keep = middle;
        } else {
            limit = middle - 1;
        }
    }
    keep
}

/// `text` with its middle replaced by one `ELLIPSIS`, cut down until `measure`
/// says it fits `available`.
///
/// `measure` is a parameter because the width of a string belongs to the font and
/// its glyph atlas, not to this function: the view hands over `Context::text_width`,
/// which shapes a string through the same path that paints it, so what is measured
/// is what appears, and a test brings a ruler of its own.
///
/// The middle is what goes, not the end, because every line this serves keeps its
/// meaning at the end — a file name at the end of a path, a number or a reason at
/// the end of a sentence. Eliding the tail would cost precisely the part worth reading.
fn elide_middle(measure: impl Fn(&str) -> f32, text: &str, available: f32) -> String {
    if measure(text) <= available {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let build = |keep: usize| -> String {
        let mut shortened: String = chars[..keep.div_ceil(2)].iter().collect();
        shortened.push(ELLIPSIS);
        shortened.extend(chars[chars.len() - keep / 2..].iter());
        shortened
    };
    let keep = longest_fit(&measure, &chars, available, &build);
    // A window too narrow for even the ellipsis is not told anything truer by a
    // different answer, and offering one character of either end would only
    // misrepresent both.
    if keep == 0 {
        ELLIPSIS.to_string()
    } else {
        build(keep)
    }
}

/// `text` broken into lines that each measure no wider than `available` — at
/// spaces wherever there is a space to break at, and inside a word only when that
/// word cannot fit a line by itself.
///
/// This replaces sixty-eight characters per line, a number that was neither the
/// window's width nor the font's: sixty-eight of this face at fifteen points is
/// about as wide as the narrowest window the layout allows, so the end of a long
/// message was already in the margin, and widening the window bought it nothing.
fn wrap(measure: impl Fn(&str) -> f32, text: &str, available: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let joined = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if measure(&joined) <= available {
            line = joined;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if measure(word) <= available {
            line = word.to_owned();
            continue;
        }
        // One word wider than the window: a path segment or a long number, which
        // is cut because the alternative is drawing past the side of the screen.
        let mut rest: Vec<char> = word.chars().collect();
        while measure(&rest.iter().collect::<String>()) > available {
            let build = |keep: usize| rest[..keep].iter().collect::<String>();
            // At least one character per line, so a word of any width terminates.
            let keep = longest_fit(&measure, &rest, available, &build).max(1);
            lines.push(build(keep));
            rest = rest[keep..].to_vec();
        }
        line = rest.iter().collect();
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

// This panel had carried its colours as bare literals since its first frame,
// without even a name to point at. The palette collects them now, under the
// names the rest of the family already uses.
const BG: Color = nice_common::style::STAGE;
const PANEL: Color = nice_common::style::PANEL;
const GREEN: Color = nice_common::style::GREEN;
const AMBER: Color = nice_common::style::AMBER;
const TEXT: Color = nice_common::style::TEXT;
/// The cog at rest: ready, untouched — the same ink an undo arrow wears when
/// there is something to undo.
const LIVE: Color = nice_common::style::LIVE;
/// A button label that answers nothing: the dialog's disabled default.
const DISABLED: Color = nice_common::style::DISABLED;
pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// What the operator did to a parameter. On this panel that is exactly one
/// thing: a pick of the input gate's threshold, carried from the value the
/// selector was showing to the one it shows now.
///
/// The panel's other three controls load, swap and remove model and cabinet
/// files — file operations, not parameter writes. There is no pair of values
/// a step could carry for them: what a model path held before is a file the
/// player may have deleted in between, and taking a load back would take the
/// engine's working chain with it. So the vocabulary has one kind, and that
/// kind does not pretend to be continuous: `gesture()` answers `None`, every
/// pick stands as its own step, and nothing folds. With nothing to fold there
/// is no folding key either — a number could only name a group the stack may
/// fold into, and this stack has none — so there is no `column()` to write,
/// and no branch of one to borrow a number into.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// One pick of the gate selector: from the decibels it was showing to the
    /// decibels it was clicked onto. −60 dB is the selector's word for a gate
    /// that gates nothing, and the step keeps it, because a step is written in
    /// the control's terms, not the engine's.
    Gate { from: f32, to: f32 },
}

impl Command for Step {
    /// The control and the value it was left at, in the words the selector
    /// prints its rows in — "INPUT GATE -40 dB".
    fn label(&self) -> String {
        let Self::Gate { to, .. } = *self;
        format!("INPUT GATE {to:.0} dB")
    }

    /// A pick is a whole act: a click has no travel to fold along.
    fn gesture(&self) -> Option<(u8, u64, u64)> {
        None
    }

    fn fold(&mut self, later: &Self) {
        // Never asked of this kind: the stack folds only two commands whose
        // gestures matched, and this one has none to match with. The body says
        // what folding would mean — keep the start, take the later end —
        // because the trait asks for a body, not because a call can come.
        let Self::Gate { to, .. } = self;
        let Self::Gate { to: later_to, .. } = *later;
        *to = later_to;
    }

    /// A click on the row the gate already stood on: the selector answered and
    /// the world did not move. Both values are parses of the selector's own
    /// strings, so this `==` compares two rows, not two computations.
    fn is_void(&self) -> bool {
        let Self::Gate { from, to } = *self;
        from == to
    }
}

pub struct NamUi {
    shared: Arc<NamSharedState>,
    host: Option<(Arc<crate::NamParams>, nice_plug::context::gui::GuiContext)>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    input_meter: nice_common::meter::PeakMeter,
    output_meter: nice_common::meter::PeakMeter,
    gate_open: bool,
    gate_scroll: f32,
    gate_drag: bool,
    pressed: bool,
    armed: Option<usize>,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin: it is the hand at this window's gate that is being
    /// undone, and the plugin's own truth — the paths, the engine's working
    /// chain — is a step no stack here has any business taking back. A window
    /// reopened is a window reborn: with nothing to undo.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt while the window stayed open
    /// starts listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    settings_page: bool,
    message: String,
    /// A file dialog open on its own thread, waiting to be asked what it
    /// decided, along with the button that opened it (`pick_file`).
    #[cfg(windows)]
    pending: Option<(Pick, FilePick)>,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<crate::settings::NamPreferences>>,
    #[cfg(feature = "standalone")]
    saved_paths: Option<crate::settings::NamPreferences>,
    #[cfg(feature = "diag")]
    diag: frost::Diagnostics,
}
impl NamUi {
    pub(crate) fn set_host(
        &mut self,
        params: Arc<crate::NamParams>,
        context: nice_plug::context::gui::GuiContext,
    ) {
        self.host = Some((params, context));
    }
    /// Receives the box the window parks its `Ctrl-Z` in. The panel cannot hear
    /// the chord itself — the events come to the window, and this end only ever
    /// sees a frame — so the window hands over the mailbox and the panel reads
    /// it once a frame, at the top.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }
    fn edit_assets(&self, change: impl FnOnce(&mut crate::settings::NamPreferences)) {
        crate::asset_revision::edit(&self.shared.engine.paths, change, || {
            if let Some((params, context)) = &self.host {
                let revision = crate::asset_revision::next(
                    &self.shared.asset_sequence,
                    params.asset_revision.value(),
                );
                let setter = context.param_setter();
                setter.begin_set_parameter(&params.asset_revision);
                setter.set_parameter(&params.asset_revision, revision);
                setter.end_set_parameter(&params.asset_revision);
            }
        });
    }
    /// The gate's one door: the selector's pick and a walked history step both
    /// come through here and nowhere else. The mirror the meters and the
    /// selector read, and the persisted paths — through the same
    /// `edit_assets` door a path change uses, so a host is told the instance's
    /// state moved — always move together; in standalone the settings file the
    /// act ends on follows them. It records nothing, and that is the point: a
    /// pick writes its own step from the pointer, and a walk writes through
    /// here precisely so that it does not write itself down. So there is no
    /// `replaying` flag on this panel — the only writer that could need
    /// guarding is the walk, and this door was built to not notice the stack.
    ///
    /// The value answers with nothing, because on this panel it cannot refuse:
    /// every row the selector offers is a value the paths accept, and the one
    /// refusal left, a settings file that will not save, is news for the
    /// message line rather than a step that did not happen.
    fn write_gate(&mut self, gate: f32) {
        self.shared.gate_db.store(gate);
        let value = (gate != -60.0).then_some(gate);
        self.edit_assets(|paths| paths.gate_db = value);
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let mut settings = Settings::load().0;
            settings.gate_db = value;
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step
    /// the panel refused has not happened. Running it means the gate's own
    /// door, `write_gate`, which records nothing — the walk and the hand share
    /// the door and not the bookkeeping.
    fn apply_history(&mut self, direction: Direction) {
        let Some(step) = (match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        })
        .copied() else {
            #[cfg(feature = "standalone")]
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                self.message = match direction {
                    Direction::Undo => "Nothing left to undo".into(),
                    Direction::Redo => "Nothing to redo".into(),
                };
            }
            return;
        };
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.message = format!("{} — {}", direction.word(), step.label());
        }
        match (step, direction) {
            (Step::Gate { from, .. }, Direction::Undo) => self.write_gate(from),
            (Step::Gate { to, .. }, Direction::Redo) => self.write_gate(to),
        }
        self.history.commit(direction);
    }

    pub fn new(shared: Arc<NamSharedState>, font: Arc<[u8]>) -> Self {
        Self {
            shared,
            host: None,
            font: font.clone(),
            icon_font: nice_common::fonts::icon_font(),
            input_meter: nice_common::meter::PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: nice_common::meter::PeakMeter::new(nice_common::timing::now_ms()),
            gate_open: false,
            gate_scroll: 0.0,
            gate_drag: false,
            pressed: false,
            armed: None,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            settings_page: false,
            message: String::new(),
            #[cfg(windows)]
            pending: None,
            #[cfg(feature = "standalone")]
            applied: Settings::load().0,
            #[cfg(feature = "standalone")]
            panel: None,
            #[cfg(feature = "standalone")]
            saved_paths: None,
            #[cfg(feature = "diag")]
            diag: frost::Diagnostics::from_bytes(&font, frost::DiagnosticsFlags::all())
                .unwrap()
                .expose_vsync(false),
        }
    }
    // Layout y increases downward; frost drawing and pointer coordinates increase upward.
    fn text(&self, ctx: &mut Context, y: f32, text: &str, size: f32, color: Color) {
        ctx.text(0.0, -y, &self.font, text, size, TEXT_WEIGHT, color, 1.0);
    }
    fn button(&self, ctx: &mut Context, y: f32, label: &str, enabled: bool, default: bool) {
        ctx.rectangle(0.0, -y, 285.0, 18.0, PANEL, 0.5);
        self.text(
            ctx,
            y,
            label,
            17.0,
            if !enabled {
                DISABLED
            } else if default {
                GREEN
            } else {
                TEXT
            },
        );
    }
    /// Pick a model. Every platform offers this: the engine refuses the files it
    /// cannot run, and a dialog is the only way to reach those refusals.
    ///
    /// A cancelled pick leaves no trace. It used to leave a message blaming a
    /// host for the ambiguity — `rfd`'s synchronous picker answers `None` both
    /// when the apartment it was handed refuses it and when the user presses
    /// Cancel — and on Windows there is no longer an apartment for it to be
    /// handed (`pick_file`).
    fn choose_model(&mut self) {
        #[cfg(windows)]
        self.pick_file(Pick::Model, "NAM model", MODEL_FILTERS);
        #[cfg(not(windows))]
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("NAM model", MODEL_FILTERS)
            .pick_file()
        {
            self.accept_model(path);
        }
    }
    /// Ask for the dialog on a thread of its own, which is what Windows needs
    /// and why the answer arrives on a later frame rather than under the finger
    /// that pressed the button.
    ///
    /// `rfd`'s synchronous picker builds the common item dialog on the calling
    /// thread and shows it in the apartment it finds there. A hosted plugin's
    /// interface thread has been prepared twice before the plugin asks for
    /// anything: `winit` initialises COM when it makes a window
    /// (`winit-0.30.13/src/platform_impl/windows/window.rs:1442`), and
    /// `baseview` calls `OleInitialize` and `RegisterDragDrop` for the editor
    /// window it hands the host
    /// (`baseview-0.3.3/src/platform/win/window.rs:315-341`). `rfd`'s own
    /// `CoInitializeEx` then answers `S_FALSE` and the dialog runs on an
    /// apartment whose flags and OLE state belong to the toolkit.
    ///
    /// What that costs was measured in nice-rack: every folder the dialog offers
    /// fills at once — Documents, a folder inside it, a folder typed into the
    /// path bar — except Downloads, the one folder whose items the shell hands
    /// over asynchronously, which sits at "Working on it…" for as long as the
    /// dialog stays open. The same build run as a standalone application, whose
    /// picking thread belongs to it alone, fills Downloads like any other
    /// folder. Two winit toolkits report this dialog and this folder on this
    /// `rfd` version — issues 263 ("once I open more than one window") and 316
    /// ("shows 'Processing…' and never completes… any other folder immediately
    /// displays its contents") in `PolyMeilex/rfd` — and 316 carries the fix
    /// that worked there: the async picker.
    ///
    /// `AsyncFileDialog` builds the identical dialog — it calls the same
    /// `pick_file`, `backend/win_cid/file_dialog.rs:62-64` — on a thread `rfd`
    /// spawns for it, where `CoInitializeEx` returns `S_OK` because nothing was
    /// initialised before (`:14-29`), and hands back something to ask later
    /// rather than a path to have now. Which part of a toolkit's apartment the
    /// shell's delivery was waiting on — the OLE initialisation, the registered
    /// drop target, the message filter — nothing here can say, and this does not
    /// need to: the dialog now asks nothing of anything but a thread it shares
    /// with `rfd`, and the thread the plugin paints on never stops painting.
    ///
    /// The other platforms keep the dialog on this thread. There the alternative
    /// would come to a stop: `rfd`'s macOS path builds its panel through
    /// `run_on_main` and settles it from the main run loop's completion handler,
    /// after a `MainThreadMarker::new_unchecked` that assumes the caller is that
    /// thread (`rfd-0.17.2/src/backend/macos/modal_future.rs:68,87-103`), so
    /// waiting for it here — the only thread a Cocoa editor gets — would wait on
    /// itself.
    #[cfg(windows)]
    fn pick_file(&mut self, pick: Pick, name: &'static str, filters: &'static [&'static str]) {
        if self.pending.is_some() {
            // One dialog at a time; the open one owns the answer.
            return;
        }
        self.pending = Some((
            pick,
            Box::pin(
                rfd::AsyncFileDialog::new()
                    .add_filter(name, filters)
                    .pick_file(),
            ),
        ));
    }
    /// Ask an open dialog whether it has answered, from every frame. Asking from
    /// the frame clock is also what makes a waker that does nothing enough: the
    /// next frame asks again whether or not the wake arrives.
    ///
    /// An editor closed while its dialog is still open drops the pick with the
    /// rest of the view; the dialog's thread finds its send refused, so the
    /// choice is dropped rather than applied to a window that went away.
    #[cfg(windows)]
    fn collect_pick(&mut self) {
        let Some((pick, mut future)) = self.pending.take() else {
            return;
        };
        let mut cx = std::task::Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(Some(file)) => {
                let path = file.path().to_path_buf();
                match pick {
                    Pick::Model => self.accept_model(path),
                    Pick::Cabinet => self.accept_cab(path),
                }
            }
            // Cancelled, which is the user changing their mind and not an error.
            Poll::Ready(None) => {}
            Poll::Pending => self.pending = Some((pick, future)),
        }
    }
    /// The chosen model, handed to the loader the same way from either road.
    fn accept_model(&mut self, path: PathBuf) {
        self.edit_assets(|paths| {
            paths.model_name = path.file_name().map(|s| s.to_string_lossy().into_owned());
            paths.model_path = Some(path);
        });
        self.shared.engine.revision.fetch_add(1, Ordering::Release);
    }
    /// Pick a cabinet impulse. The same dialog, on the same road as a model: the
    /// thread rules that move a model dialog off the painting thread do not care
    /// which file the dialog is being asked for.
    fn choose_cab(&mut self) {
        #[cfg(windows)]
        self.pick_file(Pick::Cabinet, "Cabinet impulse response", CABINET_FILTERS);
        #[cfg(not(windows))]
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Cabinet impulse response", CABINET_FILTERS)
            .pick_file()
        {
            self.accept_cab(path);
        }
    }
    /// The chosen impulse, handed to the loader the same way from either road.
    /// Reloading is what puts it in the chain: the revision bump is how the
    /// preparation thread learns that the paths it was given have changed.
    fn accept_cab(&mut self, path: PathBuf) {
        self.edit_assets(|paths| paths.cabinet_path = Some(path));
        self.shared.engine.revision.fetch_add(1, Ordering::Release);
    }
}
impl Process for NamUi {
    fn process(&mut self, ctx: &mut Context, _dt: f32) {
        // First, so that a choice the dialog made arrives before the frame that
        // would have drawn the line naming it.
        #[cfg(windows)]
        self.collect_pick();
        self.shared.gate_db.store(
            self.shared
                .engine
                .paths
                .lock()
                .unwrap()
                .gate_db
                .unwrap_or(-60.0),
        );
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let accepted = self.shared.engine.accepted.lock().unwrap().clone();
            if let Some(paths) = accepted
                && self.saved_paths.as_ref() != Some(&paths)
            {
                let mut settings = Settings::load().0;
                let gate = settings.gate_db;
                settings.preferences = paths.clone();
                settings.gate_db = gate;
                match settings.save() {
                    Ok(()) => self.saved_paths = Some(paths),
                    Err(error) => self.message = error,
                }
            }
        }
        #[cfg(feature = "standalone")]
        if self.settings_page {
            // The page owns the panel, including the chord: an ask heard here
            // is emptied out rather than kept, because a step that walked the
            // gate while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            let down = ctx.mouse_button_down(frost::MouseButton::Left);
            let clicked = down && !self.pressed;
            self.pressed = down;
            let mut panel = self.panel.take().unwrap_or_else(|| {
                let saved = Settings::load().0;
                let mut panel = AudioPanel::new(
                    saved.clone(),
                    self.applied.clone(),
                    saved,
                    !Settings::exists(),
                );
                panel.refresh();
                panel.note = (!self.message.is_empty()).then(|| self.message.clone());
                panel
            });
            panel.live_frames = Some(self.shared.buffer_frames.load(Ordering::Relaxed));
            if let Some(paths) = self.shared.engine.accepted.lock().unwrap().clone() {
                let gate = panel.draft.gate_db;
                panel.draft.preferences = paths.clone();
                panel.draft.gate_db = gate;
                panel.saved.preferences = paths;
                panel.saved.gate_db = gate;
            }
            let size = self.shared.logical_size();
            let window = nice_common::ui::window_geometry(
                [size.width, size.height],
                *self.shared.window_pos.lock().unwrap(),
                panel.draft.window,
            );
            let event = panel.process(
                ctx,
                &self.font,
                clicked,
                Vec::new(),
                window,
                crate::standalone::control::available(),
                crate::standalone::control::request,
            );
            self.applied = panel.applied.clone();
            if matches!(event, Some(Event::Back | Event::Applied)) {
                self.settings_page = false;
                self.message.clear();
            }
            self.panel = Some(panel);
            #[cfg(feature = "diag")]
            self.diag.process(ctx, _dt);
            return;
        }
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows at the panel's
        // corner. It runs here, above everything this view reads of the gate,
        // so the picture drawn below is the picture after the walk, and the
        // requests are handled in event order. The mirror published a few lines up
        // cannot be left stale by it: the walk's own door republishes it.
        let ask = self.chords.take();
        if let Some(direction) = ask {
            self.apply_history(direction);
        }
        self.text(ctx, -260.0, "NICE NAM", 32.0, TEXT);
        let mut rows: Vec<(String, bool, bool)> = Vec::new();
        {
            rows.push(("LOAD MODEL".into(), true, false));
            // Every build has a cabinet engine now, so these two are live
            // everywhere and a refused impulse comes back as the loader's own
            // message rather than as a row that cannot be pressed.
            rows.push(("LOAD CABINET".into(), true, false));
            rows.push(("REMOVE CABINET".into(), true, false));
            let paths = self.shared.engine.paths.lock().unwrap().clone();
            let model_line = format!(
                "Model: {}",
                paths.model_name.as_deref().unwrap_or("None (bypass)")
            );
            let cab = paths
                .cabinet_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or("None".into());
            let cabinet_line = format!("Cabinet: {cab}");
            let status = self.shared.engine.status.lock().unwrap().clone();
            // Measured before any of it is drawn. The window can be dragged to its
            // minimum, and a line wider than it is not clipped — it runs past the
            // side of the screen and is gone, which for a refusal message means the
            // reason and the number you were told about both disappearing together.
            let room = (self.shared.logical_size().width - 2.0 * EDGE_INSET).max(160.0);
            let (model_shown, cabinet_shown, status_shown) = {
                let width =
                    |text: &str, points: f32| ctx.text_width(&self.font, text, points, TEXT_WEIGHT);
                (
                    elide_middle(|text| width(text, 18.0), &model_line, room),
                    elide_middle(|text| width(text, 18.0), &cabinet_line, room),
                    status
                        .lines()
                        .flat_map(|line| wrap(|text| width(text, 15.0), line, room))
                        .take(5)
                        .collect::<Vec<String>>(),
                )
            };
            self.text(ctx, 15.0, &model_shown, 18.0, GREEN);
            self.text(ctx, 48.0, &cabinet_shown, 18.0, TEXT);
            // Only the standalone owns a device, so only it has gaps to report.
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                let gaps = crate::DROP_OUTS.load(Ordering::Relaxed);
                self.text(
                    ctx,
                    71.0,
                    &format!("X-runs: {gaps}"),
                    15.0,
                    if gaps == 0 { GREEN } else { AMBER },
                );
            }
            for (i, line) in status_shown.iter().enumerate() {
                self.text(ctx, 95.0 + i as f32 * 23.0, line, 15.0, TEXT);
            }
        }
        let (w, h) = ctx.size();
        let fit = (w / 900.0).clamp(0.45, 1.0);
        let now = nice_common::timing::now_ms();
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);
        // The family's foot: the bar at twenty-eight of fit above the edge,
        // the house numerals under it, and the IN and OUT words riding the
        // same line outside the rails - each rail anchored at the border it
        // reads from, the channel between them the only stretch that grows
        // with the window. The same law nice-rack's master pair keeps, and
        // the row every other panel's meters now stand on.
        let meter_y = -h / 2.0 + 28.0 * fit;
        let in_word = "IN";
        let out_word = "OUT";
        let in_w = ctx.text_width(&self.font, in_word, 14.0 * fit, TEXT_WEIGHT);
        let out_w = ctx.text_width(&self.font, out_word, 14.0 * fit, TEXT_WEIGHT);
        let (half, meter_x) = meter_row(w, fit, in_w, out_w);
        let input_hover = self.input_meter.draw_rail(
            ctx,
            &self.font,
            [-meter_x, meter_y],
            half,
            fit,
            nice_common::meter::INCOMING,
            nice_common::meter::RAIL_TOP_DB,
        );
        self.output_meter.draw_rail(
            ctx,
            &self.font,
            [meter_x, meter_y],
            half,
            fit,
            nice_common::meter::OUTGOING,
            nice_common::meter::RAIL_TOP_DB,
        );
        let word_edge = 14.0 * fit;
        ctx.text(
            -w / 2.0 + word_edge + in_w / 2.0,
            meter_y,
            &self.font,
            in_word,
            14.0 * fit,
            TEXT_WEIGHT,
            TEXT,
            1.0,
        );
        ctx.text(
            w / 2.0 - word_edge - out_w / 2.0,
            meter_y,
            &self.font,
            out_word,
            14.0 * fit,
            TEXT_WEIGHT,
            TEXT,
            1.0,
        );
        if !self.gate_open && input_hover {
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!("INPUT GATE  {:.0} dB", self.shared.gate_db.load()),
                fit,
            );
        }
        const GATE_BUTTON: usize = usize::MAX - 1;
        const SETTINGS_BUTTON: usize = usize::MAX;
        let cog = !self.settings_page && crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let size = self.shared.logical_size();
        let (gx, gy) = (size.width / 2.0 - 26.0, size.height / 2.0 - 22.0);
        let cog_hover = cog
            && ctx
                .mouse_position()
                .is_some_and(|[x, y]| (x - gx).abs() <= 16.0 && (y - gy).abs() <= 16.0);
        if cog {
            ctx.text(
                gx,
                gy,
                &self.icon_font,
                "\u{f6aa}",
                nice_common::fonts::TOOLBAR_ICON_SIZE,
                400.0,
                if cog_hover { AMBER } else { LIVE },
                1.0,
            );
        }
        // Shared Rack-sized icons; Load/Save inherit these dimensions too.
        let arrows = Pair::toolbar(
            [gx - 16.0 - 42.0 - 18.0 - 8.0, gy],
            Ink {
                // Where the chrome of this panel is drawn, so the arrows
                // sit on the title's plane and not under the chrome behind
                // it.
                z: 1.0,
                ..Default::default()
            },
        );
        let hover = ctx.mouse_position().and_then(|[x, y]| {
            if self.gate_open {
                return None;
            }
            if input_hover {
                return Some(GATE_BUTTON);
            }
            if cog_hover {
                return Some(SETTINGS_BUTTON);
            }
            let y = -y;
            if x.abs() > 285.0 {
                return None;
            }
            rows.iter()
                .enumerate()
                .find(|(i, (_, enabled, _))| {
                    *enabled && (y - (-205.0 + *i as f32 * 40.0)).abs() < 18.0
                })
                .map(|(i, _)| i)
        });
        for (i, (label, enabled, default)) in rows.iter().enumerate() {
            self.button(ctx, -205.0 + i as f32 * 40.0, label, *enabled, *default);
        }
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let rising = down && !self.pressed;
        // An arrow gets the first claim on a press while the gate's selector is
        // shut. With it open the popup owns the pointer, and a press beside the
        // rows closes the popup — the same answer the rest of the panel gives
        // that press — rather than walking the stack and closing it in one
        // click.
        if rising
            && !self.gate_open
            && let Some([mx, my]) = ctx.mouse_position()
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }
        if rising {
            self.armed = hover;
        }
        let click = if !down && self.pressed && self.armed == hover {
            hover
        } else {
            None
        };
        self.pressed = down;
        if self.gate_open {
            if ctx.key_down(frost::KeyCode::Escape) {
                self.gate_open = false;
            }
            let items: Vec<_> = [-80, -70, -60, -50, -40, -30, -20]
                .into_iter()
                .map(|db| (format!("{db} dB"), db.to_string()))
                .collect();
            let gate = self.shared.gate_db.load();
            let selected = items
                .iter()
                .position(|(_, raw)| raw.parse::<f32>().ok() == Some(gate))
                .unwrap_or(2);
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                nice_common::dropdown::Placement::Centred([110.0 * fit, 11.0 * fit]),
                1.1,
                rising,
                &items,
                selected,
                "-60",
                "INPUT GATE",
                false,
                &mut self.gate_scroll,
                &mut self.gate_drag,
            );
            if let Some(index) = response.picked {
                let gate = items[index].1.parse::<f32>().unwrap();
                // The step starts from the value the selector was showing —
                // the mirror it drew its tick from — read here, before the
                // write, because the write is what buries it. It ends on the
                // row's own number, the value the door actually lands. A click
                // is a whole act, and this is where its step is written down:
                // at the pointer that made it, the only place on this panel a
                // step is ever written.
                let from = self.shared.gate_db.load();
                self.write_gate(gate);
                self.history.record(Step::Gate { from, to: gate });
                self.gate_open = false;
            } else if rising && !response.consumed {
                self.gate_open = false;
            }
        }
        if let Some(row) = click {
            if row == GATE_BUTTON {
                self.gate_open = true;
                self.gate_scroll = 0.0;
                self.gate_drag = false;
            } else if row == SETTINGS_BUTTON {
                #[cfg(feature = "standalone")]
                {
                    self.panel = None;
                    self.settings_page = true;
                }
            } else {
                match row {
                    0 => self.choose_model(),
                    1 => self.choose_cab(),
                    2 => self.edit_assets(|paths| paths.cabinet_path = None),
                    _ => {}
                }
            }
        }
        self.text(
            ctx,
            h / 2.0 - 105.0,
            &self.message.chars().take(75).collect::<String>(),
            14.0,
            AMBER,
        );
        // The two arrows, painted last of the chrome, so no row, plate or
        // popup comes over them, and first to answer a press. What the
        // keyboard
        // does with a chord, this panel also offers to the pointer, so a
        // player who gated the input too tight has a thing to point at to get
        // the old threshold back. Where there is no line of news to print —
        // a hosted build — the dim arrow is the whole answer for a direction
        // with nothing to take.
        let mouse = ctx.mouse_position();
        nice_common::presets::draw_pending(ctx, &self.icon_font, &arrows);
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);
        #[cfg(feature = "diag")]
        self.diag.process(ctx, _dt);
    }
}

/// The meter row's law, as the rack's master pair and the phase and wah
/// keep it, measured inward from the borders: word at the edge, air, rail -
/// each rail anchored at the border it reads from, so the margins hold
/// whatever the window and the channel between the rails is the one stretch
/// allowed to scale with the glass. The rails share the family's meter half
/// and keep a gutter at the middle before they may meet. Returns the shared
/// half and each rail's centre distance from the middle of the panel.
fn meter_row(w: f32, fit: f32, in_w: f32, out_w: f32) -> (f32, f32) {
    let (edge, air) = (14.0 * fit, 8.0 * fit);
    let margin = edge + in_w.max(out_w) + air;
    let half = (165.0 * fit).min((w / 2.0 - margin - 24.0).max(0.0) / 2.0);
    (half, w / 2.0 - margin - half)
}

#[cfg(test)]
mod tests {
    use super::{
        Command, Direction, ELLIPSIS, History, Ink, Pair, Step, elide_middle, meter_row, wrap,
    };

    /// A ruler on which every character is ten units wide, so that fitting is
    /// arithmetic. These hold the algorithm to its contract; what a string of this
    /// project's actual font actually measures is `Context::text_width`'s business,
    /// and the view hands it over as the measuring function.
    fn ruler(text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    #[test]
    fn what_already_fits_is_handed_over_untouched() {
        assert_eq!(
            elide_middle(ruler, "Model: AC50.nam", 200.0),
            "Model: AC50.nam"
        );
        assert_eq!(wrap(ruler, "one two three", 200.0), ["one two three"]);
        // A status that says nothing draws nothing, rather than an empty line
        // taking up the room of one that says something.
        assert!(wrap(ruler, "", 200.0).is_empty());
    }

    #[test]
    fn a_shortened_line_keeps_its_end_and_never_overflows() {
        // The file name is what the line exists to show, so it survives the cut,
        // and so does the label in front of it. The ellipsis counts against the
        // room available instead of being added to a line already full.
        let path = r"Model: C:\Gear\Captures\AC50 Mk.I - Clean + Bright.nam";
        let shown = elide_middle(ruler, path, 300.0);
        assert!(
            shown.chars().count() < path.chars().count(),
            "not cut at all"
        );
        assert!(ruler(&shown) <= 300.0, "{shown} measures {}", ruler(&shown));
        assert!(shown.starts_with("Model:"), "lost the label: {shown}");
        assert!(
            shown.ends_with("Bright.nam"),
            "lost the capture's name: {shown}"
        );
        assert!(
            shown.contains(ELLIPSIS),
            "no mark where the middle was: {shown}"
        );
    }

    #[test]
    fn a_space_the_width_of_one_character_offers_the_ellipsis_alone() {
        // Nothing honest fits in less than the mark itself. What matters is that
        // the search terminates and says so, rather than promising a character it
        // cannot show or spinning on the question.
        assert_eq!(elide_middle(ruler, "abcdefghij", 5.0).chars().count(), 1);
    }

    #[test]
    fn wrapping_breaks_at_a_space_before_it_breaks_anywhere_else() {
        assert_eq!(
            wrap(ruler, "aaaaaaaaaa bbbbbbbbbb cccccccccc", 100.0),
            ["aaaaaaaaaa", "bbbbbbbbbb", "cccccccccc"]
        );
    }

    #[test]
    fn a_word_wider_than_the_window_is_cut_rather_than_allowed_to_run_off() {
        let long = "z".repeat(25);
        let lines = wrap(ruler, &long, 100.0);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.chars().count())
                .collect::<Vec<_>>(),
            [10, 10, 5],
            "{lines:?}"
        );
        assert_eq!(lines.concat(), long, "cutting lost characters");
    }

    /// The two halves of one walk, done the way every caller does them: read
    /// the tip, run it, and tell the stack to move only once the world has.
    fn walk(history: &mut History<Step>, direction: Direction) -> Option<Step> {
        let step = match direction {
            Direction::Undo => history.undo(),
            Direction::Redo => history.redo(),
        }?;
        let step = *step;
        history.commit(direction);
        Some(step)
    }

    fn gate(from: f32, to: f32) -> Step {
        Step::Gate { from, to }
    }

    #[test]
    fn every_pick_of_the_gate_is_its_own_step() {
        // The selector has rows and no travel, so this panel has no continuous
        // act whose frames could fold; what stands in its place is the rule
        // that two picks are two acts, walked out in both directions.
        let mut history = History::default();
        history.record(gate(-60.0, -40.0));
        history.record(gate(-40.0, -50.0));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gate(-40.0, -50.0)),
            "the last pick goes back first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gate(-60.0, -40.0)),
            "the pick before it stands on its own, not folded into the one after"
        );
        assert!(
            walk(&mut history, Direction::Undo).is_none(),
            "the past runs out quietly"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(gate(-60.0, -40.0)),
            "and the future walks forward in order"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(gate(-40.0, -50.0)),
            "one pick at a time"
        );
        assert!(
            walk(&mut history, Direction::Redo).is_none(),
            "and so does the future"
        );
    }

    #[test]
    fn a_pick_that_left_the_gate_where_it_was_records_nothing() {
        let mut history = History::default();
        history.record(gate(-60.0, -40.0));
        walk(&mut history, Direction::Undo);
        // A click on the row the gate already stood on: the selector answered
        // and the world did not move.
        history.record(gate(-60.0, -60.0));
        assert!(history.can_redo(), "a nothing does not eat the redo");
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(gate(-60.0, -40.0))
        );
        walk(&mut history, Direction::Undo);
        history.record(gate(-60.0, -60.0));
        assert!(
            !history.can_undo(),
            "and it is not a step to take back either"
        );
    }

    #[test]
    fn a_step_names_the_gate_in_the_words_the_panel_prints() {
        // The row's own words, including its word for silence: -60 dB is what
        // the selector calls a gate that gates nothing, and that is what the
        // step says, not what the engine stores.
        assert_eq!(gate(-60.0, -40.0).label(), "INPUT GATE -40 dB");
        assert_eq!(gate(-40.0, -60.0).label(), "INPUT GATE -60 dB");
        assert_eq!(
            gate(-60.0, -40.0).gesture(),
            None,
            "a pick is a whole act; there is no gesture for the stack to fold on"
        );
    }

    /// The pair as the panel places it, so the test argues about the same
    /// numbers the drawing does: the cog's centre, its grab's reach, and the
    /// fixed count back from it.
    fn arrows(w: f32, h: f32) -> Pair {
        let (gx, gy) = (w / 2.0 - 26.0, h / 2.0 - 22.0);
        Pair::toolbar([gx - 16.0 - 42.0 - 18.0 - 8.0, gy], Ink::default())
    }

    #[test]
    fn the_arrows_stand_on_the_cogs_line_clear_of_everything() {
        // A pair that does not scale, at the corner of a panel that does: the
        // place has to hold at every size the window can be resized to, which
        // is what these three are.
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (crate::DEFAULT_SIZE.width, crate::DEFAULT_SIZE.height),
            (1_600.0, 1_000.0),
        ] {
            let arrows = arrows(w, h);
            let (gx, gy) = (w / 2.0 - 26.0, h / 2.0 - 22.0);
            // The line they share: the pair's centre is the cog's own y, and
            // it is the cog's grab that decides the x below.
            assert_eq!(arrows.at[1], gy, "the pair sits on the cog's line");
            // The redo's click box stops four pixels short of that grab —
            // sixteen around its centre — so a press on the line belongs to
            // exactly one of them, at every window size.
            assert!(
                arrows.redo()[0] + arrows.touch < gx - 16.0,
                "the redo reaches the cog's grab at {w} x {h}"
            );
            // Inside the window, both boxes and not just their ink.
            assert!(
                arrows.redo()[0] + arrows.touch <= w / 2.0,
                "the redo's box leaves the window at {w} x {h}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "the undo's box leaves the window at {w} x {h}"
            );
            assert!(
                arrows.at[1] + arrows.touch < h / 2.0,
                "the pair's ink touches the top edge at {w} x {h}"
            );
            // Above the topmost button row's press band: the rows stand at
            // layout y -205, -165 and -125 with a band of ±18 each, and the
            // pair is on nobody's row.
            assert!(
                arrows.at[1] - arrows.touch > 205.0 + 18.0,
                "the pair reaches the LOAD MODEL band at {w} x {h}: its floor is {}",
                arrows.at[1] - arrows.touch
            );
            // Clear of the title, measured with a stated metric and no
            // rendering: this face sets six-tenths of its body as an advance,
            // so its 32-point glyphs are 19.2 at the widest, and eight to the
            // twelve is the round figure above that. "NICE NAM", centred at
            // x 0, ends at half its width — and the pair's box starts well
            // right of there.
            let title_end = "NICE NAM".len() as f32 * (8.0 * (32.0 / 12.0)) / 2.0;
            assert!(
                arrows.at[0] - arrows.touch > title_end,
                "the pair stands on the title at {w} x {h}: the box starts at {} \
                 and the title ends at {title_end}",
                arrows.at[0] - arrows.touch
            );
            // And clear of the gate's selector, which is centred and reaches at
            // most its button's 110 plus the frame's border of 1.5 and padding
            // of 9, all scaled by the panel's `fit` — so 120.5 at its widest,
            // at a window 900 or wider — while the pair's box never stands
            // nearer the centre than 224 in any window this panel can shrink to.
            assert!(
                arrows.at[0] - arrows.touch > 120.5,
                "the centred selector would reach the pair at {w} x {h}"
            );
        }
    }

    /// The meters' foot, measured: word at the border, air, rail - the rail
    /// anchored there whatever the window, the channel between the rails the
    /// only stretch that grows, and the middle gutter kept before a rail may
    /// cross it.
    #[test]
    fn the_meter_row_anchors_at_the_borders() {
        let (in_w, out_w) = (18.0, 26.0);
        let mut channel = 0.0;
        for w in [640.0f32, 900.0, 1_600.0] {
            let fit = (w / 900.0).clamp(0.45, 1.0);
            let (half, meter_x) = meter_row(w, fit, in_w, out_w);
            let edge = 14.0 * fit;
            // The rail's outer end keeps word, air and edge off its border.
            let outer = meter_x + half;
            assert!(
                (w / 2.0 - outer - (edge + out_w.max(in_w) + 8.0 * fit)).abs() < 1e-3,
                "{w}: the rail drifted off its border"
            );
            // The word, printed at its edge, keeps the air between it and
            // the rail's outer end.
            assert!(
                outer <= w / 2.0 - edge - out_w - 7.0 * fit,
                "{w}: the rail reaches the word's box"
            );
            // The middle gutter stands between the rails in every window,
            // and the channel between them grows as the window does.
            let next = meter_x - half;
            assert!(next > 23.0, "{w}: the rails crossed the middle");
            assert!(
                2.0 * next > channel,
                "{w}: the channel between the rails did not grow with the window"
            );
            channel = 2.0 * next;
            assert!(half > 0.0, "{w}: the rails gave up the glass entirely");
        }
    }
}
