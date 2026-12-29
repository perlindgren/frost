mod flow_canvas;
mod host_profile;
mod ledger;
mod thread_cpu;
mod timing;
use crate::{
    Settings,
    layout::{Side, Target},
    routing::audio::MASTER_WIRE_KEY,
    routing::{Channels, NodeId},
    runtime::{Card, Junction, Runtime, wire_slot_key},
};
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_clap_host::{Descriptor, Entry};
use nice_common::{
    meter::PeakMeter,
    style,
    ui::{AudioPanel, Event, PageScope},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};
use timing::TimingMeter;

type Loader = Box<dyn FnMut(&Path) -> Result<Entry, String>>;
/// A CLAP that has been picked up and is waiting to be placed: the entry it
/// came from, the descriptors it holds, where the operator aimed, and — when
/// the aim was one half of the empty rack's wire — the width that half's end
/// of the wire actually carries.
struct Choosing {
    entry: Entry,
    path: PathBuf,
    descriptors: Vec<Descriptor>,
    placement: Option<Target>,
    /// What the aimed-at wire would hand the card, once the card is known.
    /// Only a wire with a conversion circle on it offers a choice of side to
    /// land on, so this is `Some` only beside such a circle — on an empty
    /// rack's wire or on any wire of a populated chain, by [`chain_split`].
    want: Option<Channels>,
}
struct Dropped {
    path: PathBuf,
    point: Option<[f32; 2]>,
    captured: bool,
}
/// Whether a path names something this rack can load: a CLAP file, or a `.clap`
/// bundle, which is a directory whose name carries the extension. Two callers
/// ask it and must not disagree — the drag, which promises a copy before
/// anything lands, and the landing, which still has to say so when a folder of
/// pictures arrives anyway.
fn is_clap(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("clap"))
}
/// One wire's meter: its peak-hold, the gain trim (dB) the user sets by
/// dragging the expanded meter as a slider, whether the meter is
/// expanded (`open`) or minimised to the stub box on the wire, and — like
/// the trim and the phase, and kept by the rack like them — which of two
/// laws its peak-hold reads by. A plain meter holds the family's law:
/// over full scale is a report, latched red until somebody clicks it
/// away, because in a rack the meter that caught the clip is often not
/// the one the operator is looking at. A hot meter, switched by a
/// double-click on the meter face, keeps the same column and reads
/// −48…+24 in it, folded at full scale: the bottom half carries −48…0,
/// the top half 0…+24, so 0 dBFS stands at the column's middle, marked like
/// any other six. The marks above full scale go red and the ones below keep
/// the plain colour. Its bar and its peak line read on past full scale: the part
/// of the bar above the 0 dBFS line, and the marker standing there, are drawn red
/// where a plain meter's column stops, and that red walks back down with the
/// drive — an overshoot inside the mode's budget ([`HOT_DB`], the trim's own
/// ±[`crate::TRIM_DB`]) is the drive the trim beside the meter was set to ask
/// for, so it reports nothing. The stub and the digits brighten with it the way a
/// plain meter's do on the way up, and the ground the column stands on is the one
/// face that keeps the colour it has at rest. What the mode moves is the *report*
/// line: only what passes the ceiling turns bar, peak line, stub, digits and
/// ground red together, and that stays red until a click. The mode marks a folded
/// stub — all the meter there is — with a red frame, the corner readout whenever
/// it is drawn at all, and an open meter's own stub edges with red at the width
/// they already have. Closing
/// collapses the track only — the peak-hold keeps ticking, so the stub
/// can show activity by colour, and the dB readout stands on. The engine
/// keeps its own linear copy of the trim so it survives a closed meter
/// and rack rebuilds; the mode travels with the meter, not the signal.
struct WireMeter {
    /// One peak-hold per drawn lane. A stereo wire — and the engine folds
    /// any wider wire into its second lane — shows lane 0 and lane 1 side
    /// by side; a mono wire has only lane 0 and its second lane stays
    /// silent, so every folded reading below, which the stub colour and
    /// the corner digits take, is exactly what a single meter used to say.
    peaks: [PeakMeter; 2],
    gain_db: f32,
    /// Whether the track is expanded. The rack's word for an opened meter.
    open: bool,
    /// Whether the operator left this wire as an open circuit, so that the
    /// signal stops at the stub box. Called `open_circuit` and not `open`
    /// because in this file `open` already means a meter someone expanded,
    /// and the two have nothing to do with each other: a collapsed track can
    /// be carrying nothing and an expanded one can be broken.
    open_circuit: bool,
}
impl WireMeter {
    /// The meter's level across its lanes: whatever is loudest. The rack
    /// reads this where it draws or reports one value per wire — the stub
    /// colour, the corner digits — and reads the lanes separately only
    /// where it draws the track.
    fn level_db(&self) -> f32 {
        self.peaks[0].level_db().max(self.peaks[1].level_db())
    }
    /// A clip on either lane clips the wire: the operator has to
    /// acknowledge the peak the wire caught, not the lane that caught it.
    fn clipping(&self) -> bool {
        self.peaks.iter().any(PeakMeter::clipping)
    }
    /// The red the meter's own faces wear — the stub and the corner digits.
    ///
    /// Two things earn it, and the mode moves only one of them. A peak over
    /// full scale is red while it lasts, exactly as a plain meter has always
    /// worn it: the meter is in the red, and everybody can see it. And a
    /// report the meter has latched is red until somebody answers it — that
    /// is the part the mode moves, a plain meter reporting at full scale
    /// itself, a hot meter waiting until the crest passes its ceiling.
    ///
    /// For a plain meter the two are the same line, so this says exactly
    /// what [`Self::clipping`] says. For a hot meter it is the wider of the two:
    /// drive past 0 dBFS reddens the stub and the digits, the way a plain meter
    /// reddens its own on the way up, and fades with the peak when the drive
    /// backs off — it is what the trim beside the meter was set to ask for, so it
    /// is not a report. The part of the bar above full scale, and the peak line
    /// standing there, follow the same live law, [`lane_red`]. The ground the
    /// column stands on is the one face that does not: it takes its red from
    /// [`Self::clipping`] alone, so a hot meter climbing past full scale leaves
    /// the ground the colour it has at rest.
    fn wears_red(&self) -> bool {
        self.clipping()
            || self
                .peaks
                .iter()
                .any(|lane| lane.peak_db() > nice_common::meter::CLIP_DB)
    }
    /// Acknowledging clears the latch on both lanes, so one click on the
    /// wire is enough however many channels it carries.
    fn clear_clip(&mut self) {
        for lane in &mut self.peaks {
            lane.clear_clip();
        }
    }
    /// Move both lanes' latch line: the meter's mode switch, run wherever
    /// the mode moves — the double-click, a load that finds the meter
    /// already standing, the undo, a meter born hot. The readings stand;
    /// only the law the next tick reads them by changes.
    fn set_latch_ceiling(&mut self, hot: bool) {
        for lane in self.peaks.iter_mut() {
            lane.set_latch_over(if hot {
                HOT_DB
            } else {
                nice_common::meter::CLIP_DB
            });
        }
    }
    /// Start both lanes fresh at `time`, as a latching meter is born — and
    /// born reading the law the lanes already answer to: a hot meter that
    /// restarts comes back hot.
    fn restart(&mut self, time: u64) {
        for lane in self.peaks.iter_mut() {
            *lane = PeakMeter::latching_over(time, lane.latch_over_db());
        }
    }
}
/// Track presses independently of the text editor: its first click opens the
/// editor, so the second press must still be able to reset that same value.
#[derive(Default)]
struct GainClick {
    previous: Option<((u64, bool), std::time::Instant)>,
}
impl GainClick {
    fn press(
        &mut self,
        target: Option<(u64, bool)>,
        time: std::time::Instant,
    ) -> Option<(u64, bool)> {
        let previous = self.previous.take();
        let target = target?;
        if previous.is_some_and(|(old, at)| {
            old == target
                && time
                    .checked_duration_since(at)
                    .is_some_and(|elapsed| elapsed <= std::time::Duration::from_millis(350))
        }) {
            Some(target)
        } else {
            self.previous = Some((target, time));
            None
        }
    }
}
struct DropCache {
    root: crate::layout::Flow,
    moving: Option<u64>,
    targets: crate::layout::DropTargets,
}

/// The door a hosted canvas asks its window through: the panel's own window,
/// for as long as the host lets it stand. `None` before the window arrives and
/// after the host has taken it back — a weak handle's own answer, kept honest
/// by asking afresh every time — and `None` for a standalone canvas forever,
/// which owns winit frames of its own and has never needed to ask. This is how
/// a hosted rack names the window its card frames should answer to: the panel
/// is a child of the host's window, and the top of that ancestry is the frame
/// that minimises with the picture and leaves with it.
pub(crate) type PanelWindow =
    std::sync::Arc<dyn Fn() -> Option<nice_plugin::PlatformHandle> + Send + Sync>;

/// The rack's canvas.
///
/// `pub` because it rides out through [`crate::body::RackEditor`], which is the
/// `Plugin::Editor` a host names: nice-plugin's panel is `Editor<U>` for the panel's
/// own `U`, and an associated type of a public plugin cannot be built from a private
/// one. The module it lives in stays private, so nothing outside this crate can say
/// the name — only hold the panel it is inside.
pub struct RackUi {
    ui_load: thread_cpu::UiLoad,
    ui_window: Option<winit::window::WindowId>,
    ui_monitor: Option<winit::monitor::MonitorHandle>,
    ui_occluded: bool,
    drop_cache: Option<DropCache>,
    /// The rack's share of its own timing, appended to the file
    /// `FROST_PROFILE` names: the editor windows live in the idle hook, which
    /// is outside the frame frost times.
    host_profile: Option<host_profile::HostProfile>,
    /// The rack, held the way a plugin body holds it: one rack, one thread, and a
    /// frame that has to *ask* for it. This used to be a `Runtime` owned outright,
    /// which was true as long as the canvas was the only thing that ever had one.
    /// It is not the only thing now — a rack standing inside a host keeps its rack
    /// in the body that was instantiated there — and the two cannot own one between
    /// them. So the canvas holds a handle and opens a [`Main::frame`] when it wants
    /// to walk the cards, and a frame that cannot have the rack draws nothing and
    /// waits for the next beat. Which frames those are is stated on each hook.
    rack: crate::body::Main,
    loader: Loader,
    font: Arc<[u8]>,
    icons: Arc<[u8]>,
    settings: Option<AudioPanel<crate::RackPreferences>>,
    settings_page: bool,
    /// Which half of the device the open settings page is about: the two
    /// endpoint cards each open their own side, the cog opens the whole of it.
    settings_scope: PageScope,
    pressed: bool,
    /// Last frame's right button, so a break toggles on the press and not on
    /// every frame the button is held.
    pressed_right: bool,
    /// Last frame's middle button, held for the same reason
    /// [`Gui::pressed_right`] is: a meter's phase flip belongs to the press.
    pressed_middle: bool,
    drag: Option<crate::routing::NodeId>,
    scroll: f32,
    drops: VecDeque<Dropped>,
    external_drag: bool,
    vertical: f32,
    choosing: Option<Choosing>,
    dropdown_scroll: f32,
    dropdown_drag: bool,
    next_id: u64,
    input: PeakMeter,
    output: PeakMeter,
    /// Per-wire meter state, keyed `(plugin id, is_output)` — plus the
    /// master output meter under `(u64::MAX, false)`. Each entry's engine
    /// slot is reached through `wire_slot_key`: a card's two sides use
    /// `card_wire_key`, the master jack holds the single master slot.
    /// Every wire the rack carries has an entry here from the frame its
    /// card appeared, which is `watch_wires`'s job: its dB readout stands
    /// in the card's corner whether or not the meter is expanded, and its
    /// peak-hold keeps ticking either way, so the minimised stub can
    /// colour with the signal — including red, before anyone has clicked
    /// it once. Clicking the stub only collapses or re-expands the track.
    /// The gain trim itself also lives in the engine's slot table, so it
    /// survives closing the meter; this copy is what the white line and
    /// the readout draw, and what gets re-stated to the engine every
    /// tick. A card's entry outlives its card: ids are never handed out
    /// twice, so a leftover meter can only ever read silence.
    wire_meters: std::collections::BTreeMap<(u64, bool), WireMeter>,
    timing_meters: std::collections::BTreeMap<NodeId, TimingMeter>,
    /// When the cards were last asked about their solvers, in the frame
    /// clock's milliseconds. The question is a parameter query into a live
    /// plugin — cheap, but a rescan of that plugin's parameter list, so it
    /// rides a quarter-second beat like the nested widths, not every frame.
    solver_asked: Option<u64>,
    /// The ledger's two guest numbers, kept between the card loop that
    /// polls them and the header line that wears them: the hardest-solving
    /// card's pair, and the output ring's fill beside its cushion, in
    /// frames. `None` says nobody answered — no solver on any card, no
    /// watched ring on this road — and the header line keeps quiet.
    ledger_solver: Option<(f32, f32)>,
    ledger_ring: Option<(u64, u64, u64)>,
    /// The open transport's xrun tally, as the same poll that fills the
    /// ledger's guest numbers last read it: the status sentence wears it,
    /// on the title bar or the hosted canvas line alike. `None` says no
    /// transport is open to run dry — a rack that hears nothing wears no
    /// tally of zero it never earned.
    xruns: Option<u64>,
    /// The rack's own canvas pass, frame by frame: the cost every frame
    /// carries before any plugin paints, worn in amber by the `IN` card
    /// at the chain's head and joining every bar downstream in green.
    render_paint: crate::editors::Paint,
    /// Gain slider grab: `(plugin id — or `u64::MAX` for the master
    /// output — is_output, pointer height last frame)`. The drag is
    /// *relative*: each frame's pointer travel is what moves the trim, so
    /// the grab tracks the pointer, and the rack can scroll mid-drag
    /// without the gain jumping.
    gain_drag: Option<(u64, bool, f32)>,
    /// Open dB editor: `(plugin id — or `u64::MAX` for the master
    /// output — is_output)`. Clicking a corner readout edits that trim in
    /// place; the field's rect is recomputed from the card's live slot
    /// (or the OUT jack's live column) every frame, so scrolling carries
    /// the open editor along with its meter.
    gain_edit: Option<(u64, bool)>,
    gain_click: GainClick,
    /// The meter face's own double-click tracker, held apart from
    /// [`Self::gain_click`] because the two handles read the same wires for
    /// different reasons: the corner's double-click resets a trim, the
    /// face's double-click switches the meter's reading mode. A press on
    /// either handle's rect clears the other's memory, so a click on the
    /// number followed by a click on the bar is never one thought.
    meter_click: GainClick,
    /// The editor's field: frost's `TextInput` logic — buffer, caret,
    /// selection, blink — adopted from the trim's dB text when the edit
    /// opens. The rack draws it itself at the card's corner, mirroring
    /// frost's own field drawing at the `GAIN_` metrics. It wears
    /// `SignedNumber`: the trim holds a dB number, so the keyboard's
    /// alphabet has nothing to offer here, and the door leaves exactly what
    /// the commit's `parse::<f32>` can read.
    gain_input: frost::TextInput,
    /// Surg mode: the ward page takes the whole window the way the
    /// settings page does, so this is the same kind of flag — open is
    /// drawn early and everything under it returns.
    surg_page: bool,
    /// The latch `AIM` sets and a card click spends: while it stands,
    /// the next card clicked wears the lens instead of opening its
    /// editor, and the ward's toolbar button keeps its amber for it.
    surg_aim: bool,
    /// The measurement program the page's chips arrange. Draft in the
    /// same sense as the settings page's: it becomes a live session only
    /// when a run starts, and an armed run keeps the program it started
    /// with — the page reads the ward's copy, not this one, for what a
    /// standing table means.
    surg_draft: crate::surg::Program,
    /// Escape's own latch, so one held key is one Back, as on the
    /// settings page.
    surg_esc: bool,
    /// A left press that grabbed nothing, kept while the pointer holds
    /// it: the grab point and the scroll and vertical the press started
    /// from, so the rack travels under the pointer from where the hand
    /// already is instead of jumping where a wheel throws it, and
    /// whether the pointer ever travelled further than a click may.
    pan: Option<([f32; 2], f32, f32, bool)>,
    /// The last press that grabbed nothing, kept only long enough to
    /// meet its twin: the pair puts the view back where it started.
    empty_click: Option<std::time::Instant>,
    size: Option<(u32, u32)>,
    windows: crate::editors::Windows,
    overlay: Option<NodeId>,
    /// The card windows of a hosted rack: what `windows` is to the
    /// standalone, for the rack that has no winit loop of its own — one
    /// window per card, made through the window-manager doors and kept true
    /// on the panel's beat (see [`crate::frames::Frames`]).
    frames: crate::frames::Frames,
    /// This canvas's door to its window: always present, honest about whether
    /// one exists — see [`PanelWindow`].
    panel_window: PanelWindow,
    parameter_scroll: f32,
    press_origin: Option<[f32; 2]>,
    moved: bool,
    /// A conversion circle being slid along its wire: `(node, where the
    /// pointer grabbed it along the wire, the offset it had when the grab
    /// started)`. The conversion is the engine's, not the canvas's, so this
    /// moves nothing but the mark; it is kept for the stretch of wire the
    /// circle was seated on and dropped the moment that stretch goes away.
    mark_drag: Option<(NodeId, f32, f32)>,
    /// How far each conversion circle has been nudged along its own wire, by
    /// the node the compiled graph gave it. Purely a viewing preference: the
    /// graph is built without it.
    mark_offsets: std::collections::BTreeMap<NodeId, f32>,
    /// Everything the operator has done that Ctrl-Z can take back, and
    /// Ctrl-Shift-Z put back. See [`crate::history`] for what a step is and for
    /// the two rules that make the stack worth trusting.
    ///
    /// The stack is written by the setters themselves, not by the places that
    /// call them, because a step recorded at the call site is a step someone
    /// forgets to record: the same trim is written by a drag, by a click, by a
    /// typed number, and by the history itself, and only the setter knows that
    /// all four of those just happened.
    history: crate::history::History<crate::history::RackStep>,
    /// Whether what is being applied right now came out of the history rather
    /// than out of the operator's hand. Recording is switched off while this is
    /// set, which is the whole of what keeps an undo from recording itself and
    /// then undoing the undo.
    replaying: bool,
    /// The Ctrl-Z chord as it stands right now, tracked off the raw event
    /// stream. The rules of it live in `nice_common::chord`, shared with every
    /// plugin panel; see `note_history_key` for why the rack keeps its own
    /// reader instead of asking frost once a frame.
    history_chord: nice_common::chord::Chord,
    /// A step the operator asked for and the rack has not run yet — by the
    /// chord or by the button beside it. Both routes only ask; the frame runs
    /// it, because a step moves audio and only a frame may stop it.
    history_pending: nice_common::chord::Chords,
    replay_pointer: nice_common::chord::ReplayPointer,
    /// The rack's pair of preset icons and the dropdowns behind them: the
    /// same flow every panel in this family runs, with one difference —
    /// this panel's picture is not a list of numbers but the rack's whole
    /// document, a roster, a routing and byte-states, kept in the file as
    /// one `Text` payload (see `nice_common::presets`).
    saver: nice_common::presets::Saver,
    /// The space bar's memory: the whole document the rack last gave up —
    /// by a save or a load — and which side of the walk is underfoot. The
    /// rules live in `nice_common::presets::Compare`, shared with every
    /// panel; this is the rack's copy of one.
    compare: nice_common::presets::Compare,
    /// Space is a commit everywhere in this family, so it is taken on its
    /// rising edge and never twice for one press.
    was_space: bool,
    save_hot: bool,
    load_hot: bool,
    /// Whether this rack lives inside someone else's window — a DAW, or
    /// another rack. The window's title belongs to the owner then, so the
    /// status sentence the title bar carries for a standalone rack is drawn
    /// instead on the rack's own canvas, under the toolbar's icon group.
    /// The words are one sentence with two mouths, and `hosted` is which
    /// mouth speaks: a hosted rack and a desktop rack never disagree about
    /// what they just did, and neither says it twice.
    hosted: bool,
}
/// What a *level* is drawn in: the bar of an expanded track, the `main` both
/// master meters are drawn with — and so, through the shared widget's
/// `MeterColors`, their bars too. It is the house green, named once here
/// instead of repeating the same three numbers wherever a level gets a
/// rectangle, because a minimised meter colours itself with it (see
/// [`stub_color`]) and the two colours have to stay one colour: a stub that
/// brightens is saying what its own bar would say if it were drawn.
const LEVEL: Color = style::GREEN;
/// The rack's status, in words: the preset it wears — or the word `live`
/// while it wears its own unsaved work, or both sides' names while an A/B
/// walk is on — a star while the undo stack holds work no save has kept,
/// the last thing the rack said about itself, and the transport's xrun
/// tally while a transport is open. The star is the undo stack's
/// own fact rather than a feeling: the family's rule that a save is offered
/// by work, not by mood. The last fact is the runtime's message, which every
/// door in the rack already writes and each stage overwrites, so the standing
/// words are the last true statement rather than news that goes stale.
///
/// The tally stands last and eight columns wide — from zero to ninety-nine
/// million the same width — because a counter that changes width would move
/// every word before it on the hosted line, which is anchored to its right:
/// a number that counts must not shove the sentence it belongs to.
///
/// Which mouth speaks them depends on who owns the window: a standalone rack
/// says them in its title bar, a hosted one draws them on its own canvas
/// under the toolbar's icon group. One sentence, said once — and the same
/// sentence either way, so a rack in a DAW and a rack on the desktop never
/// disagree about what they just did, and neither says it twice.
fn status_line(
    preset: Option<&str>,
    dirty: bool,
    news: Option<&str>,
    xruns: Option<u64>,
) -> String {
    let mut line = preset.unwrap_or("live").to_owned();
    if dirty {
        line.push_str(" *");
    }
    if let Some(news) = news {
        line.push_str(&format!(" — {news}"));
    }
    if let Some(xruns) = xruns {
        line.push_str(&format!(" \u{b7} xruns {xruns:08}"));
    }
    line
}
/// The same sentence, addressed to the window itself.
fn caption(preset: Option<&str>, dirty: bool, news: Option<&str>, xruns: Option<u64>) -> String {
    format!("Nice Rack — {}", status_line(preset, dirty, news, xruns))
}
fn hit(mouse: Option<[f32; 2]>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|p| (p[0] - x).abs() <= w && (p[1] - y).abs() <= h)
}
/// Half-width of a stub box, in pixels. It is the width the box is drawn at,
/// the width a click is accepted over, and the distance a broken wire's line
/// stops short of its box, all from one number — so the gap a break opens can
/// never be a hair narrower or wider than the box that marks it.
const STUB_HALF: f32 = 4.0;
/// Half-height of a stub box. Taller than wide so the box reads as a terminal
/// on the wire rather than a dot on it.
const STUB_TALL: f32 = 6.0;
/// How far a stub box stands off the card's vertical edge.
const STUB_GAP: f32 = 6.0;
/// How much further out the columns are that a parallel stage's risers stand
/// in — the split on the left and the merge on the right. The gap is what
/// leaves room for a card's own short run of wire between its stub box and
/// the column its stage shares with the other cards in it, which is the only
/// part of a parallel stage's wiring that belongs to that one card.
const JUNCTION_GAP: f32 = 32.0;
/// How far above and below a wire a right-click still counts as aimed at it.
/// The line itself is 2 px wide, so without some generosity here the operator
/// would have to be exact about a target they cannot make much wider.
const BREAK_HALF: f32 = 5.0;
/// Fixed visible cable break length, measured from the meter face. Three
/// times the stub box's half-width, so a wire broken by hand shows a gap the
/// operator can see at arm's length instead of a hairline only the stub's
/// amber tint was reporting — a break that only whispers is how an open wire
/// spent a whole evening mistaken for a clip that would not die. 12 is the
/// largest this can be while the gap still stops short of a parallel stage's
/// mixer ring: the clearance from a stub face to the ring is 26 px, of which
/// the expanded meter's own grab line takes 4.5.
const BREAK_GAP: f32 = 12.0;
/// How much of a card's run is given up at an end that stands in a column more
/// than one wire passes through. The risers of a parallel stage carry every card
/// in it and are nobody's to break, and where a riser crosses a card's own row
/// the two are the same pixels; two cards meeting in a merge column are the same
/// overlap in miniature. Stepping back hands the column to the wire that ends
/// there, so the operator can aim at it and never open two circuits at once.
const RISER_KEEP: f32 = 3.0;
/// Radius of the circle the canvas draws for a width conversion, and of the
/// mixer's `+` ring it shares the look with. Seven is a hair under the mixer's
/// own ring because the gutter between two facing cards is the tightest seat a
/// circle ever gets: 38 px between the card edges, of which the two stub boxes
/// and their air take most of what a wire can cross.
const MARK_RADIUS: f32 = 7.0;
/// Air left between a circle and anything its click must not steal.
const MARK_AIR: f32 = 1.0;
/// How far from a circle's centre a click still counts as aimed at it. Held to
/// the ring plus a pixel of air on purpose: in the gutter between two facing
/// cards the stub boxes' centres are 13 px from the middle of the window and
/// their facing faces 9 px, so a hit box of `MARK_RADIUS + 2.0` or more would
/// cover both boxes and leave the operator no way to break the wire the circle
/// sits on.
const MARK_HIT: f32 = MARK_RADIUS + MARK_AIR;
/// What a circle is drawn in when the pointer is on it — `WIRE` one lift,
/// the wire's way of asking for the click.
const MARK_HOVER: Color = style::WIRE_HOVER;
/// Radius of the mixer's ring, which the canvas draws wherever several
/// branches are joined into one wire.
const MIXER_RING: f32 = 8.5;
/// How near the ring a drop must land to count as aimed at it: the ring
/// itself plus enough air that a steady hand never has to thread the needle
/// between it and the lane tails standing in the same column.
#[cfg(test)]
const JOIN_HIT: f32 = MIXER_RING + 22.0;
/// Plain split/join intersections have no glyph to leave clearance for.
/// Channel-conversion circles retain their separate radius and masking.
const RING_CLEAR: f32 = 0.0;
fn wire_box_x(x: f32, side: bool) -> f32 {
    // Stub box centres for one card: `STUB_GAP` out from each vertical card
    // edge, on the input wire for `side == false` and the output wire
    // otherwise.
    let edge = CARD_WIDTH / 2.0 + STUB_GAP;
    if side { x + edge } else { x - edge }
}
/// The column a stage's risers stand in — where its wires split out to the
/// cards of a parallel stage and merge back together.
fn junction_x(x: f32, side: bool) -> f32 {
    let edge = CARD_WIDTH / 2.0 + JUNCTION_GAP;
    if side { x + edge } else { x - edge }
}

/// The stretch of wire that belongs to one side of one card: the signal's
/// whole journey between the card's edge and the junction it reaches, so that
/// clicking anywhere along it means the same thing — this card's input, or
/// this card's output. [`wire_click`] turns it into a target no two wires can
/// share.
///
/// Where the stage has only this card, the junction is the previous stage's
/// merge column and the next one's split, so the input stretch takes in the
/// entire connector between the two cards' meters: the wire the operator
/// actually sees, from an output meter to an input meter. The output stretch
/// ends at its own merge column, because the connector beyond it is the next
/// card's input — and in the last stage too, where the run beyond the merge
/// belongs to the master wire feeding the rack's `OUT` card. Where the stage holds several
/// branches, the junction columns and the risers between them belong to the
/// stage and not to any one card: a branch's head takes its input from the
/// split column and its tail feeds the merge column, while the cards a chain
/// runs through in between only reach the junctions beside themselves, where
/// the chain hands over from one card to the next. The vertical connections
/// are never anybody's to break.
///
/// `feed` is the column the wire arrives from on the left (the head feed's `IN`
/// jack for the first stage) and `out` the column it leaves for on the right:
/// the next card's junction within a chain, the stage's merge column at a
/// branch's end.
/// A head card arriving at a shared stage's split column ignores `feed`, which
/// stands further left again.
///
/// The intervals here meet at the columns and may touch there; [`wire_click`]
/// is what decides which wire a touch belongs to. The drawing of a wire is a
/// separate matter — the parts of a stage's wiring that cross rows are drawn one
/// row at a time, each cut at its own height — so nothing here is used to put ink
/// down.
fn wire_run(x: f32, side: bool, shared: bool, feed: f32, out: f32) -> (f32, f32) {
    let edge = CARD_WIDTH / 2.0;
    if side {
        (x + edge, out)
    } else {
        (if shared { junction_x(x, false) } else { feed }, x - edge)
    }
}
/// [`wire_run`] as a click target: the same stretch, minus the few pixels at an
/// end that stands in a column two wires meet in.
///
/// A card's output finishes in a column, and a wire starts in one — the riser
/// where the stage is shared, otherwise the previous stage's merge column.
/// Wherever that is, the column itself is given to the wire that ends there and
/// the wire that starts there steps back by [`RISER_KEEP`], so a click opens
/// exactly one circuit: aiming at a riser hits neither of the wires that pass
/// it, and aiming where two cards' meters hand the signal over breaks the one
/// whose run finishes there. The two ends that stand at one of the rack's own
/// jacks — the head feed on the left, the master wire's run into the `OUT`
/// card on the right — are nobody's second wire, and are kept in full.
fn wire_click(x: f32, side: bool, shared: bool, fed: bool, feed: f32, out: f32) -> (f32, f32) {
    let (from, to) = wire_run(x, side, shared, feed, out);
    if side {
        (from, if shared { to - RISER_KEEP } else { to })
    } else {
        (
            if shared || fed {
                from + RISER_KEEP
            } else {
                from
            },
            to,
        )
    }
}
/// A fixed-length break on a horizontal cable, anchored at its meter face.
#[derive(Clone, Copy, Debug)]
struct WireGap {
    start: f32,
    end: f32,
    y: f32,
}
fn meter_gap(x: f32, y: f32, output: bool) -> WireGap {
    let face = x + if output { STUB_HALF } else { -STUB_HALF };
    if output {
        WireGap {
            start: face,
            end: face + BREAK_GAP,
            y,
        }
    } else {
        WireGap {
            start: face - BREAK_GAP,
            end: face,
            y,
        }
    }
}
fn for_connected_run(from: f32, to: f32, y: f32, gaps: &[WireGap], mut draw: impl FnMut(f32, f32)) {
    let mut cursor = from;
    while cursor < to {
        let next = gaps
            .iter()
            .filter(|gap| (gap.y - y).abs() < 0.5 && gap.end > cursor && gap.start < to)
            .min_by(|a, b| a.start.total_cmp(&b.start));
        let Some(gap) = next else {
            draw(cursor, to);
            break;
        };
        if gap.start > cursor {
            draw(cursor, gap.start);
        }
        cursor = cursor.max(gap.end);
    }
}
#[cfg(test)]
fn connected_runs(from: f32, to: f32, y: f32, gaps: &[WireGap]) -> Vec<(f32, f32)> {
    let mut runs = Vec::new();
    for_connected_run(from, to, y, gaps, |a, b| runs.push((a, b)));
    runs
}
/// The spacing between the parallel strokes that draw the channels of a
/// stereo wire. Deliberately small: two lines close together read as one
/// stereo wire, not as two wires somebody forgot to join, and at this gap
/// every click tolerance in the rack (`BREAK_HALF`, the stub boxes) still
/// covers both lanes, so a click opens the whole wire as it always did.
const WIRE_LANE_GAP: f32 = 4.0;
/// How far off the centre line lane `lane` of a `lanes`-wide wire sits.
/// The lanes straddle the wire's own line symmetrically, so a mono wire —
/// every wire before channel counts existed — sits exactly where it always
/// sat. Widths beyond two fold into the second lane the way the engine's
/// metering folds them, and the rack never draws more than two.
fn lane_offset(lane: usize, lanes: usize) -> f32 {
    (lane as f32 - (lanes.min(2) - 1) as f32 * 0.5) * WIRE_LANE_GAP
}
/// A stretch of wire, if there is one left to draw after the cut above.
/// A stereo wire is two parallel strokes a [`WIRE_LANE_GAP`] apart, the
/// pair centred on the line its mono self would have been drawn on; the
/// click targets in this file are still one per wire, lanes being a way
/// of seeing a wire and not a way of holding it.
#[allow(clippy::too_many_arguments)] // one clip band for every cable the canvas draws
fn wire_segment(
    ctx: &mut Context,
    from: f32,
    to: f32,
    y: f32,
    color: Color,
    lanes: usize,
    gaps: &[WireGap],
    band: Band,
) {
    // A lane's run is a box two px tall, and frost answers a box to the
    // band exactly: the run draws the height the glass still shows and
    // leaves the frame only when the whole of it is gone.
    for_connected_run(from, to, y, gaps, |from, to| {
        for lane in 0..lanes.clamp(1, 2) {
            if let Some((cy, chalf)) = band.rect(y + lane_offset(lane, lanes), 1.0) {
                // A box wants its extent as a size: a cable whose route
                // walks right to left hands over `to < from`, and the
                // half-length is the distance either way. A signed half
                // here is frost's `dx.max(0.0)` swallowing the wire whole.
                ctx.rectangle(
                    (from + to) / 2.0,
                    cy,
                    (to - from).abs() / 2.0,
                    chalf,
                    color,
                    0.1,
                );
            }
        }
    });
}
/// A canvas line that answers to the band: a horizontal one draws as the
/// two-px box it is, cut to the band like every other box; a vertical one
/// is cut to the band's stretch; a line the band hides whole is not drawn.
/// This is what the bypass detour - and every other polyline the canvas
/// knows - rides to stay inside the glass.
fn banded_line(
    ctx: &mut Context,
    band: Band,
    a: [f32; 2],
    b: [f32; 2],
    color: Color,
    width: f32,
    z: f32,
) {
    if (a[1] - b[1]).abs() < 0.5 {
        if let Some((cy, chalf)) = band.rect(a[1], width / 2.0) {
            ctx.rectangle(
                (a[0] + b[0]) / 2.0,
                cy,
                (b[0] - a[0]).abs() / 2.0,
                chalf,
                color,
                z,
            );
        }
    } else if let Some((lo, hi)) = band.span(a[1], b[1]) {
        ctx.line(a[0], lo, a[0], hi, color, width, z);
    }
}
/// A riser: a vertical stretch of wire at `x` between two heights, spread
/// into lanes the way [`wire_segment`] spreads a horizontal run. This is
/// what a stage's split and merge columns are: a stereo signal dropping
/// from the flow line onto a branch, or climbing back up to it, carries
/// its second channel with it as a second riser beside the first. A riser
/// is the one wire that can meet the band mid-stretch, and it is cut there:
/// a fork's column reaching above the glass stops at the edge it crosses.
fn wire_riser(
    ctx: &mut Context,
    x: f32,
    from_y: f32,
    to_y: f32,
    color: Color,
    lanes: usize,
    band: Band,
) {
    let Some((lo, hi)) = band.span(from_y, to_y) else {
        return;
    };
    for lane in 0..lanes.clamp(1, 2) {
        let x = x + lane_offset(lane, lanes);
        ctx.line(x, lo, x, hi, color, 2.0, 0.1);
    }
}
/// Whether a pointer is on a wire: anywhere along the stretch it owns within
/// [`BREAK_HALF`] of the line, or on its stub box, which is the part that is
/// always this wire's and nobody else's.
fn wire_hit(mouse: Option<[f32; 2]>, from: f32, to: f32, y: f32, box_x: f32) -> bool {
    hit(mouse, box_x, y, STUB_HALF, STUB_TALL)
        || mouse.is_some_and(|p| (from..=to).contains(&p[0]) && (p[1] - y).abs() <= BREAK_HALF)
}
/// A meter body outranks a cable hit. Collapsed meters only own their stub;
/// expanded meters also own the full vertical track outside the card.
fn meter_hit(mouse: Option<[f32; 2]>, x: f32, y: f32, side: bool, expanded: bool) -> bool {
    hit(
        mouse,
        wire_box_x(x, side),
        y,
        if expanded { 4.5 } else { STUB_HALF },
        if expanded { TRACK_HALF } else { STUB_TALL },
    )
}
/// The terminal a point stands on, judged by its meter: the stub, the
/// opened track, or the corner readout — the text field included, since
/// the field belongs to the meter and not the other way round. The wheel
/// asks this before it trims, so a tenth of a dB lands exactly on the
/// wire the pointer is already pointing at. Cards answer for both of
/// their ends and the rack's two jacks for the one they each wear.
fn meter_under(
    mouse: Option<[f32; 2]>,
    layout: &Geometry,
    w: f32,
    expanded: impl Fn(u64, bool) -> bool,
) -> Option<(u64, bool)> {
    let readout = |x: f32, y: f32, side: bool| {
        let [gx, gy] = gain_center(x, y, side);
        hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
    };
    layout
        .slots
        .iter()
        .filter(|slot| visible(slot, layout.top, layout.bottom, w))
        .find_map(|slot| {
            [false, true]
                .into_iter()
                .find(|&side| {
                    meter_hit(mouse, slot.x, slot.y, side, expanded(slot.id.0, side))
                        || readout(slot.x, slot.y, side)
                })
                .map(|side| (slot.id.0, side))
        })
        .or_else(|| {
            let out = layout.output;
            (visible(&out, layout.top, layout.bottom, w)
                && (hit(
                    mouse,
                    wire_box_x(out.x, false),
                    layout.flow,
                    STUB_HALF,
                    STUB_TALL,
                ) || readout(out.x, layout.flow, false)))
            .then_some((MASTER_WIRE_KEY, false))
            .or_else(|| {
                let input = layout.input;
                (visible(&input, layout.top, layout.bottom, w)
                    && (hit(
                        mouse,
                        wire_box_x(input.x, true),
                        layout.flow,
                        STUB_HALF,
                        STUB_TALL,
                    ) || readout(input.x, layout.flow, true)))
                .then_some((INPUT_JACK.0, true))
            })
        })
}
fn card_lead(x: f32, side: bool, split: f32, merge: f32, bypassed: bool) -> (f32, f32) {
    let endpoint = if bypassed {
        wire_box_x(x, side)
    } else {
        x + if side {
            CARD_WIDTH / 2.0
        } else {
            -CARD_WIDTH / 2.0
        }
    };
    if side {
        (endpoint, merge)
    } else {
        (split, endpoint)
    }
}
fn bypass_path(x: f32, y: f32, clearance: f32) -> [[f32; 2]; 4] {
    let left = wire_box_x(x, false);
    let right = wire_box_x(x, true);
    [
        [left, y],
        [left, y + TRACK_HALF + clearance],
        [right, y + TRACK_HALF + clearance],
        [right, y],
    ]
}
const TRACK_HALF: f32 = 56.0;
/// The ceiling a hot meter reads to, in dBFS: the whole overshoot the trim
/// beside it can ask for — one budget, stated once, and the wah's response
/// strip raises to the same number.
const HOT_DB: f32 = crate::TRIM_DB;
/// Where a reading sits on an open track, as a fraction of the column: 0
/// at the −48 dB floor, 1 at the meter's ceiling — full scale plain, +24
/// hot. Bars, peak lines and scale marks all map through it.
///
/// A plain meter spreads its 48 dB over the whole column, as it always
/// has. A hot meter keeps the same column but folds it at full scale:
/// −48…0 fills the bottom half and 0…+24 fills the top, so 0 dBFS stands
/// at the column's middle — on the wire line, exactly where the stub box
/// and the unity gain line already sit. The halves earn their pixels:
/// the sub-full-scale half keeps a 6 dB mark every 7 px, the overshoot
/// half every 14, and the whole difference between the modes is where
/// the readings land, never how tall the meter is.
fn meter_pos(db: f32, hot: bool) -> f32 {
    let db = db.max(-48.0);
    if hot {
        if db <= 0.0 {
            (db + 48.0) / 96.0
        } else {
            0.5 + db / (2.0 * HOT_DB)
        }
    } else {
        (db + 48.0) / 48.0
    }
    .clamp(0.0, 1.0)
}
/// The red a bar and a peak marker wear: the meter's report, or the marker's own
/// standing above full scale. Both are drawn by the mode and only one of them
/// stays. A crest past full scale is red while it lasts, on a plain meter and on
/// a hot one alike — the overshoot half of a hot meter's column is drawn in this
/// red, and its peak line carries the red as far above the line as it stands.
/// Driving a card into a modeled stage is content somebody chose, so that red
/// walks back down the column with the drive that made it. What the mode moves is
/// the *report*: a plain meter reports at full scale itself, a hot meter waits
/// until the crest passes its +24 dBFS ceiling, and a report reddens the whole
/// bar and holds it until a click. The ground the column stands on is not drawn
/// by this law: it follows [`WireMeter::clipping`] alone, so a hot meter climbing
/// past full scale leaves the ground the colour it has at rest.
fn lane_red(clip: bool, db: f32) -> bool {
    clip || db > nice_common::meter::CLIP_DB
}
/// Where a hot meter's bar changes colour, as a fraction of the column, and
/// `None` for a plain meter.
///
/// The line is full scale itself, which the folded hot scale parks at the
/// column's middle, on the wire line the stub hangs on: below it the bar is the
/// level's own green, above it the bar is red, because that much of it is signal
/// no scale was promised for. A plain meter has no such line to split on — its
/// full scale is the column's top edge — so its bar is one colour, [`lane_red`].
fn bar_split(hot: bool) -> Option<f32> {
    hot.then_some(meter_pos(0.0, true))
}
/// The colour of one scale mark standing at `db`.
///
/// A hot meter reddens the marks above full scale and nothing else. Those are
/// the overshoot the mode exists to read; at and below full scale the scale is
/// the one the operator already reads by, and the mode has taken only their
/// pixels — recolouring them as well would leave nothing on the track saying
/// which part of the scale is the ordinary one. Nor does a clip brighten
/// them: these red marks are the mode's whole telling on the scale, and a
/// scale lit end to end on top of them says nothing new.
///
/// A plain meter keeps the law it has always had: a clip brightens every
/// division of the scale it was caught on, so a meter in a report is legible
/// from across the room, and a meter at rest draws its marks in the plain
/// wire colour.
fn mark_color(hot: bool, db: f32, clip: bool) -> Color {
    if hot {
        if db > nice_common::meter::CLIP_DB {
            nice_common::knob::RED
        } else {
            style::WIRE
        }
    } else if clip {
        style::TICK_CLIP
    } else {
        style::WIRE
    }
}
/// A hot meter's 0 dBFS side markers: two red bars standing exactly where the
/// stub box shows beside the meter column — the same offset, the same width,
/// the same height — so the mode repaints those marks rather than adding any
/// mark of its own. They are drawn in the open meter's pass, over the stub box,
/// which the rack has already painted at this point.
///
/// Half-width and offset are derived from the stub box and the column at the
/// call, since the marks are precisely the box's visible flanks.
const _: () = assert!(STUB_HALF > 3.0, "the stub box must overhang the column");
/// The half-height of one ordinary scale mark.
const TICK_HALF_H: f32 = 0.5;
/// The red frame a hot meter wears on the faces that are all it has: always on
/// a folded stub box, since that box is then the whole meter, and on the corner
/// readout whenever that box is drawn at all. Both ride their box's own
/// extents, so the mode resizes nothing and adds no box that unity would have
/// left off. An open meter wears no frame on its stub: it marks the mode with
/// the red flanks on the box's own edges instead, see the hot mark in
/// [`Gui::paint_wire_meter`] and [`stub_is_folded`].
fn hot_outline(ctx: &mut Context, x: f32, y: f32, half_w: f32, half_h: f32) {
    for [x0, y0, x1, y1] in [
        [x - half_w, y - half_h, x + half_w, y - half_h],
        [x - half_w, y + half_h, x + half_w, y + half_h],
        [x - half_w, y - half_h, x - half_w, y + half_h],
        [x + half_w, y - half_h, x + half_w, y + half_h],
    ] {
        ctx.line(x0, y0, x1, y1, nice_common::knob::RED, 1.5, 0.4);
    }
}
/// Whether a press lands on the body of one wire's meter: the stub box, or
/// the open track around it — the same column whether the meter reads plain
/// or hot, since the mode changes a meter's scale, never its size. The two
/// are one face: a double-click that starts on a collapsed stub and lands
/// its second press on the track that stub just opened is still one thought
/// about one meter, which is why the double-click detector keys on the wire
/// and not on the pixels.
fn meter_face_hit(
    mouse: Option<[f32; 2]>,
    track: [f32; 2],
    key: (u64, bool),
    meters: &std::collections::BTreeMap<(u64, bool), WireMeter>,
) -> bool {
    hit(mouse, track[0], track[1], STUB_HALF, STUB_TALL)
        || meters.get(&key).is_some_and(|meter| meter.open)
            && hit(mouse, track[0], track[1], 4.5, TRACK_HALF)
}
/// Relative drag mapping: each pixel of pointer travel turns the trim by
/// 0.05 dB, and that rate grows exponentially with the drag's speed (px
/// per frame), so a slow, careful drag keeps fractions-of-a-dB control
/// while a fast flick sweeps the range in a swipe. The result clamps to
/// the ±[`crate::TRIM_DB`] dB the track spans.
fn gain_drag_delta(px: f32, gain_db: f32) -> f32 {
    (gain_db + px * 0.05 * (px.abs() / 8.0).exp()).clamp(-crate::TRIM_DB, crate::TRIM_DB)
}
/// Parse the editor's draft: a comma stands in for the decimal point,
/// and anything that is not a plain, finite dB value is no value at all.
fn parse_gain(text: &str) -> Option<f32> {
    text.trim()
        .replace(',', ".")
        .parse::<f32>()
        .ok()
        .filter(|db| db.is_finite())
        .map(|db| db.clamp(-crate::TRIM_DB, crate::TRIM_DB))
}
/// The track height a gain dB sits at — the inverse mapping the white
/// gain line is drawn from.
fn gain_line_y(gain_db: f32, wire_y: f32) -> f32 {
    wire_y - TRACK_HALF
        + 2.0 * TRACK_HALF * ((gain_db + crate::TRIM_DB) / (2.0 * crate::TRIM_DB)).clamp(0.0, 1.0)
}
/// The trim a wire shows *before* its meter exists: the engine's own
/// linear factor in dB, over the ±[`crate::TRIM_DB`] dB the track spans, so
/// the number in the card's corner is the gain the wire is actually applying
/// and not a placeholder. A key the slot table does not hold is unity —
/// the value `corner_label` leaves without a corner at all.
fn engine_gain_db(linear: Option<f32>) -> f32 {
    linear.map_or(0.0, |gain| {
        (20.0f32 * gain.log10()).clamp(-crate::TRIM_DB, crate::TRIM_DB)
    })
}
/// What a card's corner reads: the trim the rack is applying on that wire,
/// and whether the meter there is in the red — by
/// [`WireMeter::wears_red`], the one law the stub is coloured by too, so a
/// corner turns red together with the track it belongs to, and not one
/// element of a meter at a time.
///
/// The number comes out of the rack's own state: the wire's meter where the
/// rack has one, the engine's slot table where it has none, and the two are
/// kept in step because every commit writes both. Nothing here is asked of
/// a plugin, so the readout stands on a card for a plugin the rack knows
/// nothing about beyond its name and its pin count. `open` is not an input
/// at all: a collapsed meter and a wire whose stub was never clicked read
/// the same number as an expanded one.
fn corner_reading(wire: Option<&WireMeter>, engine_linear: Option<f32>) -> (f32, bool) {
    match wire {
        Some(meter) => (meter.gain_db, meter.wears_red()),
        None => (engine_gain_db(engine_linear), false),
    }
}
/// What a card's corner prints for a trim, if it prints at all: the dB
/// value to one decimal, sign included — and nothing at unity, unless the
/// wire's own drag holds the pointer. While that drag runs the corner is
/// its live readout, so it prints straight through unity and falls blank
/// only when the release answers a wire at unity. The blank is decided on
/// the string the corner would have drawn, so a trim of −0.04 dB, which
/// would print `−0.0`, stands in the same blank as the exact `0.0` a
/// double-click reset leaves behind. The box follows the number: a corner
/// with nothing to print is not drawn at all, while its rect stays exactly
/// where it was — the click that opens the editor and the double-click
/// that resets never had to find a drawn box to land on.
///
/// A meter that inverts its terminal always prints, even at unity: the
/// `Ø` is the number's sign written out in words, and one state drawn by
/// one readout means the reading and the operation can never drift apart.
fn corner_label(gain_db: f32, inverted: bool, dragging: bool) -> Option<String> {
    let shown = format!("{:+.1}", gain_db);
    let number = if shown == "+0.0" || shown == "-0.0" {
        dragging.then_some(shown)
    } else {
        Some(shown)
    };
    match (number, inverted) {
        (Some(number), true) => Some(format!("Ø {number}")),
        (number, false) => number,
        (None, true) => Some("Ø".into()),
    }
}
/// Where a meter born on this wire opens: the trim the rack remembered for it,
/// if the rack remembered one, otherwise the gain the engine is applying, and
/// unity where it has no word from either. The remembered value comes first
/// because on a resumed rack the audio has not run — the slot table holds no
/// key until the chain reaches the audio side — so a meter that opened at the
/// engine would open at unity and then, a frame later, be pushed to the
/// operator's own number by the tick pass that re-states every meter. Reading
/// the file first is what lets a resumed rack show the trim it was left at
/// before it has made a sound.
fn remembered_trim(remembered: Option<f32>, engine_linear: Option<f32>) -> f32 {
    remembered.unwrap_or_else(|| engine_gain_db(engine_linear))
}
/// A meter for one wire, born collapsed at a trim already known in dB and
/// at the reading mode the rack remembers for its terminal. It is built
/// latching: a clip a plain meter catches stays on the stub until somebody
/// clicks it away, which is the point of a meter nobody is watching; a hot
/// meter is born with its latch line already at the overshoot ceiling.
fn new_wire_meter(gain_db: f32, hot: bool, time: u64) -> WireMeter {
    let mut meter = WireMeter {
        peaks: [PeakMeter::latching(time); 2],
        gain_db,
        open: false,
        open_circuit: false,
    };
    meter.set_latch_ceiling(hot);
    meter
}
/// What colour a stub box is drawn in, for a wire whose meter may or may not
/// exist yet.
///
/// The meter's own red outranks the rest. A peak over full scale puts the
/// stub in the red for as long as that peak stands — the same thing the open
/// track says with its bar, so a minimised meter says it too. How long the
/// red stays is the one part the meter's mode decides: a plain meter latched
/// at full scale, so its red is a report that waits for somebody to
/// acknowledge it, whatever the wire is doing now, because the one thing a
/// meter nobody is watching has to survive is the peak it was not watching
/// for. A hot meter's report line has moved up to the overshoot ceiling, so
/// its red rides the peak and goes when the drive backs off; only a crest
/// past the ceiling is kept for a click. See [`WireMeter::wears_red`].
///
/// Everything else bright is one colour, [`LEVEL`], the green the rack's meters
/// draw their level bars in, and it is earned by signal and by nothing else:
/// a meter joins the green at or above the rack's meter gate, because signal
/// coming through this wire right now is worth knowing on a canvas of stubs
/// nobody has opened — and it is worth knowing *in the meter's own colour*, so
/// that an operator who has seen a green bar on an opened track reads a green
/// stub the same way, with nothing new to learn. Borrowing the stub a colour of
/// its own would have made the rack say one thing two ways. An expanded track
/// is no reason for green: an opened meter sitting over a silent wire has
/// nothing to say, and a stub that went bright on the mere fact of its track
/// standing open would shout about a control the operator moved themselves
/// while the wire behind it carries nothing.
///
/// Strictly below the gate, the stub keeps the plain wire colour it has always
/// worn, so a rack at rest is as quiet as it looks. The live bar's level is the
/// one compared, not the held peak: the gate asks what is passing now, and a
/// peak the release long since walked down would keep a wire bright for a second
/// after the sound stopped.
///
/// A wire the operator left broken sits between the clip and the level, in
/// amber.
/// It is not a report about the audio — nothing is coming through, so the gate
/// has nothing to say about it — it is a control someone moved, and amber is
/// what this rack already wears for that: [`nice_common::knob::AMBER`] is the
/// colour a knob takes on once it is off its default, and the rack's knobs
/// define the colour by being touched, not by being loud. Reading a stub amber
/// therefore costs the operator nothing new, and it outranks green because a
/// silent stub that is silent *by hand* must not be mistaken for one that is
/// loud by accident. The clip still outranks the break: a wire
/// broken after it clipped has both to report, and the peak nobody has read yet
/// is the one that cannot be allowed to disappear under a colour the operator
/// chose themselves.
fn stub_color(stub: Option<&WireMeter>, gate_db: f32, wire: Color) -> Color {
    if stub.is_some_and(WireMeter::wears_red) {
        nice_common::knob::RED
    } else if stub.is_some_and(|meter| meter.open_circuit) {
        nice_common::knob::AMBER
    } else if stub.is_some_and(|meter| meter.level_db() >= gate_db) {
        LEVEL
    } else {
        wire
    }
}
/// Whether a stub box is all its meter's face right now: the meter is folded,
/// or has no meter entry at all. A folded stub is then the only face the mode
/// can mark, so it always wears [`hot_outline`]'s red frame; an open meter says
/// the mode with its red flanks on the same box instead, never both.
fn stub_is_folded(
    meters: &std::collections::BTreeMap<(u64, bool), WireMeter>,
    key: (u64, bool),
) -> bool {
    !meters.get(&key).is_some_and(|meter| meter.open)
}
/// Put a meter on every wire the rack carries, keyed the way the GUI keys
/// its slots (`wire_slot_key`) — so the same entry that shows a card's wire
/// also holds its trim against the engine, and the master jack keyed
/// `(u64::MAX, false)` gets its one entry too. Meters are *born* here and not
/// at the first click on a stub:
/// peak detection may not wait for someone to open a track, because a stub
/// with no meter behind it has nothing to colour itself with and reads green
/// through any amount of clipping.
///
/// A meter is also born knowing whether its wire is an open circuit, for the
/// same reason the trim is read from the rack and not from the engine: on a
/// resumed rack the audio has not run yet, so the slot table holds no key, and
/// a stub that asked the engine would draw one frame of unbroken wire before
/// the tick pass re-stated the break.
///
/// An entry that is already there is left exactly where the operator left it
/// — the trim they set, whether the track is expanded, whether the wire is
/// broken, the mode they double-clicked its meter into, and a clip they
/// have not acknowledged — so this is called every
/// frame and changes nothing except for the wires that are new.
fn watch_wires(
    meters: &mut std::collections::BTreeMap<(u64, bool), WireMeter>,
    ids: impl IntoIterator<Item = u64>,
    mut remembered: impl FnMut(u64, bool) -> Option<f32>,
    mut gain_of: impl FnMut(u64) -> Option<f32>,
    mut open_of: impl FnMut(u64, bool) -> bool,
    mut hot_of: impl FnMut(u64, bool) -> bool,
    time: u64,
) {
    for id in ids {
        // The master jack is one wire — the rack's output. It has no
        // input side to meter: whatever feeds the jack is whatever the
        // mixer summed, and the jack's own meter reads the result.
        // The input jack is one wire too — the capture as it enters the
        // rack, after its trim — and it has no output side: the cards
        // downstream carry their own input meters from there.
        let sides: &[bool] = if id == MASTER_WIRE_KEY {
            &[false]
        } else if id == INPUT_JACK.0 {
            &[true]
        } else {
            &[false, true]
        };
        for &side in sides {
            let key = (id, side);
            if meters.contains_key(&key) {
                continue;
            }
            let gain_db = remembered_trim(
                remembered(id, side),
                wire_slot_key(id, side).and_then(&mut gain_of),
            );
            meters.insert(
                key,
                WireMeter {
                    open_circuit: open_of(id, side),
                    ..new_wire_meter(gain_db, hot_of(id, side), time)
                },
            );
        }
    }
}
pub(crate) fn short(text: &str, count: usize) -> String {
    if text.chars().count() <= count {
        text.into()
    } else {
        format!(
            "{}…",
            text.chars()
                .take(count.saturating_sub(1))
                .collect::<String>()
        )
    }
}
const CARD_WIDTH: f32 = 186.0;
/// The corner readout's type size. frost's `TextInput` lays its cursor,
/// clicks and caret out in its own metrics — a 0.6 em advance, padded
/// 10 px, 16 visible columns — and the rack's field reuses that logic
/// as it is, so the readout draws at the same size the field will.
const GAIN_TEXT: f32 = 18.0;
const GAIN_CHAR_W: f32 = GAIN_TEXT * 0.6;
const GAIN_PAD: f32 = 10.0;
const GAIN_COLS: usize = 16;
/// Half-extents of the field's rect: the value's five characters and a
/// pad on each side, and room for the caret. The value is drawn centred
/// in the rect, not pinned to its left padding as frost's own
/// popup-sized field does — `ctx.text` centres the layout on the point
/// given, so a value keeps the same pixels in the readout and in the
/// open field; the corner the readout blanks at unity is the one value
/// only the opened field spells out.
const GAIN_HALF_W: f32 = 5.0 * GAIN_CHAR_W / 2.0 + GAIN_PAD;
const GAIN_HALF_H: f32 = 12.0;
/// How far a corner box sits inside the card's edges, on both axes: the
/// card keeps a margin of its own colour around every box, so each box
/// reads as its corner without crowding the card's border.
const GAIN_INSET: f32 = 6.0;
/// How far a corner readout's centre sits from the card's centre,
/// vertically: the box tucked `GAIN_INSET` inside the card's top or
/// bottom edge. The card's shape line is measured against it, so the
/// two anchors cannot drift apart.
const GAIN_CORNER_Y: f32 = TRACK_HALF - GAIN_HALF_H - GAIN_INSET;
/// The card's name, standing above its centre.
const NAME_TEXT_Y: f32 = 10.0;
/// The centre of one wire's dB readout: the output trim in the card's
/// bottom-right corner, the input trim in its top-left — each box
/// tucked `GAIN_INSET` inside the corner of the edge its wire leaves
/// (or enters).
fn gain_center(x: f32, y: f32, side: bool) -> [f32; 2] {
    let sx = CARD_WIDTH / 2.0 - GAIN_HALF_W - GAIN_INSET;
    if side {
        [x + sx, y - GAIN_CORNER_Y]
    } else {
        [x - sx, y + GAIN_CORNER_Y]
    }
}
/// The card's shape line (`stereo → stereo`), centred in the space the
/// name and the output readout leave: the exact midpoint of their two
/// anchors, so it reads as the middle voice of the card rather than as
/// a caption pinned under either number.
fn layout_text_y(y: f32) -> f32 {
    y + (NAME_TEXT_Y - GAIN_CORNER_Y) / 2.0
}
/// How far apart two neighbouring card columns stand. The gutter between
/// two facing stub boxes is this step less the 103 px to each box's outer
/// face, so it must leave real air — the wire run plus a whole conversion
/// circle with its pins (18 px across) — for the circle between two cards
/// to read as a circle on a wire and not as one piece of plumbing. The wider
/// step also leaves room between consecutive split/join columns.
const COLUMN_STEP: f32 = 288.0;
/// The capture jack the engine wires the rack's head against. The engine
/// names its own two jacks `NodeId(0)` and `NodeId(u64::MAX)`; the second is
/// the master wire the canvas already keys by [`MASTER_WIRE_KEY`], and this
/// is the first — which the canvas now draws as a card, so it needs the id
/// in its own terms. It carries one metered wire, keyed `(0, true)`: the
/// capture trimmed as it enters the rack, with a trim corner of its own and
/// an outgoing break switch for the feed to the whole graph.
const INPUT_JACK: NodeId = NodeId(0);
/// How an endpoint card says the rate it was opened at: kilohertz, the way
/// the device page spells it, and a dash where the rack has never opened a
/// stream at all — a rack that has applied nothing yet has no rate to show,
/// and inventing 48 kHz for it would be the card lying about the device.
fn rate_text(hz: Option<f32>) -> String {
    let Some(hz) = hz else {
        return "—".to_string();
    };
    let khz = hz / 1000.0;
    if (khz - khz.round()).abs() < 0.05 {
        format!("{} kHz", khz.round() as i64)
    } else {
        format!("{khz:.1} kHz")
    }
}
/// Which half of the device page a click on an endpoint card opens.
///
/// A card answers for one side of the route, so it opens that side — except
/// on a platform whose transport is one driver carrying both directions on
/// one clock. Windows is that platform: the backend row there offers `ASIO`
/// and `no audio (dummy)` and nothing else, and `nice_common::asio_io` opens
/// a single driver for both streams (README §Audio settings), so a half page
/// opens a decision it cannot finish — the `IN` card's page reaches neither
/// the output device nor the ASIO copy rows, and the `OUT` card's cannot
/// touch the capture feeding it, yet each Apply reopens the one stream both
/// sides share. There the whole page is the smallest thing that can answer
/// what the click asked. macOS runs two cpal streams, one per direction, and
/// Linux registers one JACK port per direction, so the half page stays the
/// honest unit there.
fn card_page_scope(side: PageScope, one_driver_both_ways: bool) -> PageScope {
    if one_driver_both_ways {
        PageScope::All
    } else {
        side
    }
}
#[derive(Clone, Copy)]
struct Slot {
    id: NodeId,
    x: f32,
    y: f32,
}
#[derive(Clone)]
struct Geometry {
    slots: Vec<Slot>,
    /// The rack's own `IN` card, standing in the first column. Like `output`
    /// it is a slot as far as the canvas is concerned, and like it nothing
    /// places, deletes or drags it — but it carries no meter and no trim
    /// either, because nothing on the rack's side of it is measured.
    input: Slot,
    /// The rack's own `OUT` card: a slot like any other as far as the
    /// canvas is concerned — its own column, its own stub, its own
    /// corner readout — except that nothing ever places, deletes or
    /// drags it, so it stands apart from `slots` and every loop that
    /// walks them.
    output: Slot,
    top: f32,
    bottom: f32,
    flow: f32,
    max_vertical: f32,
    /// The clip band this frame draws within: from the apron line above
    /// the master meters to the canvas top below the toolbar. Every cable,
    /// card, stub and meter the canvas paints answers to it.
    band: Band,
}
/// One lane of a stage as the canvas sees it: its cards in order, and the
/// stage-local column span the lane occupies. A lane that runs the whole
/// stage spans `0..width`, exactly as every lane did before lanes learned
/// to start and stop partway along a stage; a shorter lane shares the stage
/// with its neighbours and opens or closes at one of the stage's interior
/// boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GuiLane {
    /// The lane's cards, in the order the wire runs through them.
    ids: Vec<NodeId>,
    /// The stage-local column the lane's first card stands in.
    start: usize,
    /// One past the stage-local column of its last possible card — the
    /// boundary its tail runs out to.
    end: usize,
}
/// What the `IN` card's own DSP bar reports. The engine clocks the head
/// card's `incoming` as the time from the block's first instant until the
/// first plugin sees a sample — the capture being fed, its trim, the
/// metering of the wire that carries it — which is exactly the input path's
/// own share of the block, and nothing of the head card's processing, which
/// the head card reports for itself. No audio has run yet, or the rack is
/// empty, is no bar at all, the same silence every card's bar keeps until
/// its first block.
fn input_load(
    head: Option<nice_rack_engine::audio::ProcessingTime>,
) -> Option<nice_rack_engine::audio::ProcessingTime> {
    head.map(|head| nice_rack_engine::audio::ProcessingTime {
        incoming: 0.0,
        added: head.incoming.max(0.0),
    })
}
fn groups(cards: &[Card]) -> Vec<Vec<GuiLane>> {
    crate::runtime::branches(cards)
        .iter()
        .map(|stage| {
            stage
                .iter()
                .map(|branch| GuiLane {
                    ids: branch.cards.iter().map(|card| card.id).collect(),
                    start: branch.start,
                    end: branch.end,
                })
                .collect()
        })
        .collect()
}
/// How wide a stage is: one past the last column any of its lanes reaches.
fn stage_width(lanes: &[GuiLane]) -> usize {
    lanes.iter().map(|lane| lane.end).max().unwrap_or(1)
}
/// Where a stage's boundary ring stands. Boundary `0` and boundary `width`
/// are the stage's own split and merge columns, exactly as they always were;
/// an interior boundary sits in the air between the two columns it divides —
/// clear of both cards' stub boxes — so the ring reads as belonging to the
/// stage rather than to either card facing it.
fn ring_x(base_x: f32, boundary: usize, width: usize) -> f32 {
    if boundary == 0 {
        junction_x(base_x, false)
    } else if boundary >= width {
        junction_x(base_x + (width - 1) as f32 * COLUMN_STEP, true)
    } else {
        base_x + boundary as f32 * COLUMN_STEP - COLUMN_STEP / 2.0
    }
}
/// The boundaries where a shared stage wears a collar, with the collar's
/// shape: a bar (`true`) where lanes part or continue, a plus (`false`)
/// where lanes gather. The stage's own ends always wear one — the trunk
/// feeds boundary `0` and leaves from boundary `width`, so both need their
/// air gap whatever the lanes do in between. An interior boundary wears one
/// when lanes part there (two or more lanes start), gather there (two or
/// more end), or trade over (a lane ending or starting while another
/// crosses through). A boundary crossed by nothing and touched by only one
/// lane is no junction at all, and wears nothing.
fn stage_rings(lanes: &[GuiLane]) -> Vec<(usize, bool)> {
    if lanes.len() < 2 {
        return Vec::new();
    }
    let width = stage_width(lanes);
    (0..=width)
        .filter_map(|boundary| {
            let starts = lanes.iter().filter(|lane| lane.start == boundary).count();
            let ends = lanes.iter().filter(|lane| lane.end == boundary).count();
            let crossing = lanes
                .iter()
                .filter(|lane| lane.start < boundary && boundary < lane.end)
                .count();
            (boundary == 0
                || boundary == width
                || starts >= 2
                || ends >= 2
                || (starts + ends >= 1 && crossing >= 1))
                .then_some((boundary, ends < 2))
        })
        .collect()
}
/// The two columns one stage's risers stand in, worked out from the same
/// helpers that draw the wires so a conversion circle is placed by the same
/// arithmetic the wiring uses and never by a copy of it.
#[derive(Clone, Copy)]
struct StageColumn {
    /// The column its branches drop out of, left of the stage.
    split: f32,
    /// The column they gather back into, right of the stage — which is also
    /// where a join ring stands whenever the stage runs branches in parallel.
    merge: f32,
    /// Where the wire arriving at this stage begins: the previous stage's
    /// `merge`, or the face of the rack's own `IN` card for the first stage.
    feed: f32,
    /// The canvas column its boundary `0` stands in: the column its first
    /// cards share, which for a lane that starts mid-stage is no longer the
    /// leftmost slot the stage happens to own.
    base: f32,
    /// How many columns the stage runs.
    width: usize,
}
/// Where a stage's boundary ring stands, in the same columns the wiring
/// drawing uses.
fn boundary_ring_x(stage: &StageColumn, boundary: usize) -> f32 {
    ring_x(stage.base, boundary, stage.width)
}

fn stage_columns(stages: &[Vec<GuiLane>], slots: &[Slot], input_x: f32) -> Vec<StageColumn> {
    let mut columns: Vec<StageColumn> = Vec::with_capacity(stages.len());
    for stage in stages {
        // The stage's own first column, worked out from each lane's head
        // card by undoing the span that shifted it right; every lane agrees.
        let mut base: Option<f32> = None;
        for lane in stage {
            let Some(head) = lane.ids.first() else {
                continue;
            };
            let Some(slot) = slots.iter().find(|slot| slot.id == *head) else {
                continue;
            };
            base = Some(
                base.map_or(slot.x - lane.start as f32 * COLUMN_STEP, |past: f32| {
                    past.min(slot.x - lane.start as f32 * COLUMN_STEP)
                }),
            );
        }
        // Read before the push: a stage is fed from the column the stage
        // before it hands off in, and the first stage from the rack's `IN`.
        let feed = columns
            .last()
            .map_or(wire_box_x(input_x, true), |past| past.merge);
        // A stage with nothing to place keeps its index, because every later
        // stage is numbered against it, and borrows the rack's own column.
        let base = base.unwrap_or(input_x);
        let width = stage_width(stage);
        columns.push(StageColumn {
            split: junction_x(base, false),
            merge: ring_x(base, width, width),
            feed,
            base,
            width,
        });
    }
    columns
}

/// A stretch of drawn wire a conversion circle may be seated on: its two
/// ends in either order, the coordinate across the wire it sits on, whether
/// that wire runs up and down rather than across, and which way along it the
/// signal travels.
#[derive(Clone, Copy)]
struct Seat {
    from: f32,
    to: f32,
    cross: f32,
    vertical: bool,
    forward: f32,
}

/// One width conversion the engine actually wired, placed where the canvas
/// can draw it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct WidthMark {
    /// The conversion node in the graph the rack just compiled. The id counts
    /// down from `u64::MAX` and belongs to that graph alone, so it is good
    /// for remembering a nudge and for nothing else.
    id: NodeId,
    /// Channels on the side the signal arrives on, and on the side it leaves:
    /// how many pins the circle carries at each end.
    inputs: usize,
    outputs: usize,
    /// The coordinate across the wire, which no drag ever changes.
    cross: f32,
    /// The ends of the stretch the circle may slide along, already shrunk so
    /// that neither the ring nor its click area reaches off the wire.
    lo: f32,
    hi: f32,
    /// Which way along the wire the signal runs, `1.0` or `-1.0`, so the pins
    /// point with the signal up a riser and down one alike.
    forward: f32,
    /// Whether the wire it rides runs up and down rather than across.
    vertical: bool,
}

impl WidthMark {
    /// Where the circle is drawn: the middle of its stretch of wire, shifted
    /// along by whatever the operator has dragged it, and never off it. The
    /// conversion itself does not move — only where its mark is parked.
    fn centre(&self, offsets: &std::collections::BTreeMap<NodeId, f32>) -> [f32; 2] {
        let nudge = offsets.get(&self.id).copied().unwrap_or_default();
        let shift = ((self.lo + self.hi) * 0.5 + nudge).clamp(self.lo, self.hi);
        if self.vertical {
            [self.cross, shift]
        } else {
            [shift, self.cross]
        }
    }

    /// The coordinate a drag reads: the one that runs along the wire,
    /// whichever way that wire happens to run. The circle follows the pointer
    /// in this coordinate only; the coordinate across the wire belongs to the
    /// wire itself.
    fn along(&self, at: [f32; 2]) -> f32 {
        if self.vertical { at[1] } else { at[0] }
    }
}

/// Where each conversion the engine wired can be drawn, in the layout
/// `frame` describes.
///
/// The conversions come from `Runtime::junctions`, which reads them back out
/// of the graph `chain` compiled, so a circle here is never drawn for a wire
/// the engine did not make. What is left to work out is only where it can
/// physically sit: a circle is a disc about `2 * MARK_RADIUS` across, and the
/// gap between two facing stub boxes is barely wider than that, so every
/// candidate seat is shrunk by `MARK_HIT` at both ends and the first one with
/// room left wins. That single rule is what leaves a stretch too short for a
/// circle of its own — see [`MARK_HIT`].
fn width_marks(found: &[Junction], stages: &[Vec<GuiLane>], frame: &Geometry) -> Vec<WidthMark> {
    let columns = stage_columns(stages, &frame.slots, frame.input.x);
    let slot_of = |id: NodeId| frame.slots.iter().find(|slot| slot.id == id);
    let stage_of = |id: NodeId| {
        stages
            .iter()
            .position(|stage| stage.iter().any(|lane| lane.ids.contains(&id)))
    };
    // Which lane of which stage a card belongs to, so a wire can be seated
    // at the boundary ring its own lane opens or closes at rather than at
    // the stage's outer pair.
    let place_of = |id: NodeId| -> Option<(usize, usize)> {
        stages.iter().enumerate().find_map(|(index, stage)| {
            stage
                .iter()
                .position(|lane| lane.ids.contains(&id))
                .map(|lane| (index, lane))
        })
    };
    // Risers are drawn clamped to the visible height of the rack, so a circle
    // riding one is clamped exactly the same way.
    let row = |y: f32| y.max(frame.bottom).min(frame.top);
    // Where a card's wire becomes visible on its left, and on its right: the
    // facing edge of its own stub box.
    let left_face = |x: f32| wire_box_x(x, false) - STUB_HALF;
    let right_face = |x: f32| wire_box_x(x, true) + STUB_HALF;
    // The `IN` card carries no stub box, and is treated as though it did, so
    // that a circle between it and the first card sits exactly where one
    // between two cards sits.
    let in_face = || right_face(frame.input.x);
    // The `OUT` card does carry one, and no circle may cover it: it is where
    // the master meter lives.
    let out_face = left_face(frame.output.x);
    // Where the wire arriving at a stage starts: after the join ring when the
    // stage before it ran branches in parallel — the ring is not a card and
    // has no slot, which is what the check for a multi-branch stage stands in
    // for — or else at the face of the stub box it was fed from. A lane of
    // that stage may have ended early, at one of the stage's interior rings;
    // the wire then starts at that ring's edge instead.
    let arrives = |index: usize, from: Option<NodeId>| -> f32 {
        let feed = columns
            .get(index)
            .map_or(wire_box_x(frame.input.x, true), |column| column.feed);
        if index > 0 && stages[index - 1].len() > 1 {
            let ring = from
                .and_then(place_of)
                .filter(|(past, _)| *past == index - 1)
                .map_or(feed, |(_, lane)| {
                    boundary_ring_x(&columns[index - 1], stages[index - 1][lane].end)
                });
            return ring + MIXER_RING;
        }
        match from {
            None => in_face(),
            Some(id) => slot_of(id).map(|src| right_face(src.x)).unwrap_or(feed),
        }
    };

    // Where the master wire begins: the merge column of the last stage, or
    // the face of the `IN` card's own stub box when the rack is empty. A
    // parallel last stage hands off from the edge of its join ring, which is
    // no card and so has no stub box to measure from.
    let master_from = || -> f32 {
        let mut start = columns
            .last()
            .map_or(wire_box_x(frame.input.x, true), |column| column.merge);
        if stages.last().is_some_and(|stage| stage.len() > 1) {
            start += MIXER_RING;
        }
        start
    };

    let seats = |junction: &Junction| -> Vec<Seat> {
        let mut seats = Vec::new();
        let Some(to) = junction.to else {
            // The conversion hands to the rack's `OUT` card, so it rides the
            // master wire: from wherever that wire starts as far as the face
            // of the card's own stub box.
            seats.push(Seat {
                from: master_from(),
                to: out_face,
                cross: frame.flow,
                vertical: false,
                forward: 1.0,
            });
            return seats;
        };
        let Some(index) = stage_of(to) else {
            // Nothing in the layout answers to it, so the wire lands on the
            // join ring: this is the conversion lifting one branch to the
            // width the others arrive at before the ring gathers them — the
            // ring its own lane closes at, wherever along the stage that is.
            let Some(from) = junction.from else {
                return seats;
            };
            let (Some(index), Some(slot), Some((_, lane))) =
                (stage_of(from), slot_of(from), place_of(from))
            else {
                return seats;
            };
            let ring = boundary_ring_x(&columns[index], stages[index][lane].end);
            let side = (row(slot.y) - frame.flow).signum();
            seats.push(Seat {
                from: row(slot.y),
                to: frame.flow + side * (MIXER_RING + MARK_AIR),
                cross: ring,
                vertical: true,
                forward: -side,
            });
            // The middle row of a three-deep stage lies exactly on the flow
            // line, so its riser has no length at all. The card's own output
            // run does reach the ring, so the circle rides that instead.
            seats.push(Seat {
                from: right_face(slot.x),
                to: ring - (MIXER_RING + MARK_AIR),
                cross: slot.y,
                vertical: false,
                forward: 1.0,
            });
            return seats;
        };
        let Some(slot) = slot_of(to) else {
            return seats;
        };
        let shared = stages[index].len() > 1;
        // The ring this card's lane opens at: the stage's split column when
        // the lane runs from the stage's very start, one of its interior
        // rings otherwise.
        let head_ring = place_of(to).map_or(columns[index].split, |(_, lane)| {
            boundary_ring_x(&columns[index], stages[index][lane].start)
        });
        // On the line the whole rack flows along, rather than one of a
        // parallel stage's other rows. This is a comparison and not simply
        // `!shared`, because the middle row of a three-deep stage sits on the
        // line exactly, and a stage on its own can be scrolled off it — while
        // the trunk it hangs from stays on the line either way.
        let on_line = (slot.y - frame.flow).abs() < 1.0;
        if shared && !on_line {
            // Fed by a riser out of the trunk: the conversion belongs on it,
            // in the column the stage drops out of — the column this lane
            // drops out of — which no other wire or box occupies at this
            // height.
            seats.push(Seat {
                from: frame.flow,
                to: row(slot.y),
                cross: head_ring,
                vertical: true,
                forward: (row(slot.y) - frame.flow).signum(),
            });
        }
        seats.push(Seat {
            from: if on_line {
                arrives(index, junction.from)
            } else {
                junction_x(slot.x, false)
            },
            to: if shared {
                // A lane opening at an interior ring has no trunk between
                // the ring and its first card for a circle to ride: the
                // stretch there is the card's own lead, twelve pixels wide.
                head_ring
                    .max(junction_x(slot.x, false))
                    .min(left_face(slot.x))
            } else {
                left_face(slot.x)
            },
            cross: slot.y,
            vertical: false,
            forward: 1.0,
        });
        seats
    };

    let mut marks = Vec::with_capacity(found.len());
    for junction in found {
        for seat in seats(junction) {
            // One rule for every seat: the circle needs its ring and its
            // click area inside the stretch it was offered, and a stretch
            // with nothing left after that is a stretch it cannot ride. A
            // circle is never floated off drawn wire.
            let (first, last) = if seat.from <= seat.to {
                (seat.from, seat.to)
            } else {
                (seat.to, seat.from)
            };
            let (lo, hi) = (first + MARK_HIT, last - MARK_HIT);
            if hi < lo {
                continue;
            }
            marks.push(WidthMark {
                id: junction.id,
                inputs: junction.inputs.count(),
                outputs: junction.outputs.count(),
                cross: seat.cross,
                lo,
                hi,
                forward: seat.forward,
                vertical: seat.vertical,
            });
            break;
        }
    }
    marks
}

/// The stretch of drawn wire `from..to`, cut where every conversion circle
/// stands on it, each piece as wide as the signal that piece actually
/// carries: a wire runs into a circle at the width the conversion takes in,
/// and leaves it at the width the conversion makes. Without the cut the
/// whole stretch runs at whatever width its owner assumed, and a mono wire
/// feeding a split reads as stereo already split — a cable that looks
/// broken where an operator should see channels dividing.
///
/// Only a circle drawn inside the stretch, at the stretch's own height,
/// cuts it. A vertical mark rides a riser, and how many risers a column
/// carries is the riser's own affair. The width the caller had (`lanes`)
/// stands for every stretch no circle reaches — which on an unmarked wire
/// is all of it.
fn width_runs(
    from: f32,
    to: f32,
    lanes: usize,
    y: f32,
    marks: &[WidthMark],
    offsets: &std::collections::BTreeMap<NodeId, f32>,
) -> Vec<(f32, f32, usize)> {
    let mut cuts = marks
        .iter()
        .filter(|mark| !mark.vertical)
        .map(|mark| (mark.centre(offsets), mark.inputs, mark.outputs))
        .filter(|([x, cross], _, _)| (*cross - y).abs() < 0.5 && *x > from && *x < to)
        .collect::<Vec<_>>();
    cuts.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    if cuts.is_empty() {
        return vec![(from, to, lanes)];
    }
    let mut runs = Vec::with_capacity(cuts.len() + 1);
    let mut start = from;
    // What the first circle takes in is what the wire before it carries.
    let mut width = cuts[0].1;
    for ([x, _], _, outputs) in cuts {
        if x > start {
            runs.push((start, x, width));
        }
        start = x;
        width = outputs;
    }
    if to > start {
        runs.push((start, to, width));
    }
    runs
}

/// A meter the user can click, in the order the signal passes them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum MeterPos {
    /// The rack's own input meter: upstream of every card.
    MasterIn,
    /// One card's input (`!side`) or output (`side`) wire meter, or —
    /// keyed `(u64::MAX, false)` — the master output meter standing on
    /// the OUT jack, or — keyed `(0, true)` — the capture trim meter
    /// standing on the IN jack.
    Wire(u64, bool),
    /// The rack's own output meter: downstream of every card. The canvas
    /// face of the same reading is the master output meter, and the two
    /// acknowledge each other.
    MasterOut,
}

/// Every meter a click at `from` acknowledges: that meter, and the ones the
/// clipped signal reached after it.
///
/// "After" is the topology `runtime::chain` actually wires — stages in
/// series, each stage a set of parallel branches, each branch a serial
/// chain — read straight off `groups`, which is the same grouping the layout
/// and the graph are built from:
///
/// * a card's *output* meter owes nothing to its input meter, but a clip on
///   the way **in** came out of the same card, so the input meter owes its
///   output one;
/// * downstream is followed where the clip's **signal actually flows**:
///   rightward along its own chain past the clicked wire; onto the stage's
///   trunk where the clicked lane ends — or, when the clicked lane *is* the
///   trunk (the stage's one full-span lane), along the trunk from the
///   clicked wire itself; and from the trunk into every lane that leaves it
///   carrying. That reaches the next card of the chain, the card dropped
///   above or below the wire, and the chain onwards from where a dropped
///   lane rejoins it; a lane that left the trunk **before** the click
///   carries the signal nowhere, however far right its cards stand — the
///   branch that split off upstream keeps its report until its own red is
///   clicked, and so does every branch beside a true parallel stage;
/// * the capture entering the rack is metered twice over — the panel meter
///   above the canvas and the `IN` jack's meter standing on it, one signal with
///   two faces — so acknowledging either clears both, and both stand before
///   every card, so either clears the rack end to end;
/// * the output is last, and it has two faces too — the OUT jack's meter on the
///   canvas and the panel meter above — reading the one summed signal, so
///   acknowledging either clears both, and neither owes anything further.
fn acknowledged(from: MeterPos, stages: &[Vec<GuiLane>]) -> Vec<MeterPos> {
    let mut out = vec![from];
    let mut first_downstream = 0;
    // Where the clicked card stands, when it is a card at all: its stage,
    // its lane there, and its row within that lane. The walk below follows
    // the clip's signal from there through the stage's lane geometry.
    let mut on_wire: Option<(usize, usize, usize)> = None;
    match from {
        // Both input arms leave `first_downstream` at zero and the branch
        // empty, which is what makes the loops below walk the whole rack. The
        // `IN` jack cannot be left to the lookup after this match: `stages`
        // holds cards, and the jack is not one, so it would find no stage,
        // conclude nothing follows, and clear only itself.
        MeterPos::MasterIn => out.push(MeterPos::Wire(INPUT_JACK.0, true)),
        MeterPos::Wire(id, true) if id == INPUT_JACK.0 => out.push(MeterPos::MasterIn),
        MeterPos::MasterOut => {
            out.push(MeterPos::Wire(MASTER_WIRE_KEY, false));
            return out;
        }
        MeterPos::Wire(id, side) => {
            if !side {
                out.push(MeterPos::Wire(id, true));
            }
            let located = stages.iter().enumerate().find_map(|(stage, lanes)| {
                lanes
                    .iter()
                    .position(|lane| lane.ids.contains(&NodeId(id)))
                    .zip(
                        lanes
                            .iter()
                            .find_map(|lane| lane.ids.iter().position(|&card| card == NodeId(id))),
                    )
                    .map(|(lane, row)| (stage, lane, row))
            });
            match located {
                Some((stage, lane, row)) => {
                    first_downstream = stage + 1;
                    on_wire = Some((stage, lane, row));
                }
                None => first_downstream = stages.len(),
            }
        }
    }
    if let Some((stage, lane_ix, row)) = on_wire {
        let lanes = &stages[stage];
        let clicked = &lanes[lane_ix];
        // The column the clicked card's wire leaves at.
        let exit = clicked.start + row + 1;
        let width = lanes.iter().map(|lane| lane.end).max().unwrap_or(1);
        let trunk = |lane: &GuiLane| lane.start == 0 && lane.end == width;
        // Where the clip joins the stage's trunk. A click riding the
        // stage's lone full-span lane rides the trunk from the clicked wire
        // itself; a click on a shorter lane joins the trunk where that lane
        // ends, so the trunk is carried only from there; and a stage of
        // several full-span lanes is parallel branches of an implicit
        // trunk, which a click in one reaches only at the stage's end.
        let carried = if !trunk(clicked) {
            clicked.end
        } else if lanes
            .iter()
            .any(|lane| trunk(lane) && !std::ptr::eq(lane, clicked))
        {
            width
        } else {
            exit
        };
        for (ix, lane) in lanes.iter().enumerate() {
            for (column, id) in lane.ids.iter().enumerate() {
                let column = lane.start + column;
                // Downstream is where the signal flows: along the clicked
                // lane right of the clicked wire; along the trunk right of
                // the column it carries from; and wholly through any other
                // lane, which leaves the trunk already carrying. A lane
                // that left the trunk before the click carries the signal
                // nowhere, however far right its cards stand — the branch
                // that split off upstream keeps its report.
                let downstream = if ix == lane_ix {
                    column >= exit
                } else if trunk(lane) {
                    column >= carried
                } else {
                    lane.start >= carried
                };
                if downstream {
                    out.extend([MeterPos::Wire(id.0, false), MeterPos::Wire(id.0, true)]);
                }
            }
        }
    }
    for stage in &stages[first_downstream.min(stages.len())..] {
        for lane in stage {
            for id in &lane.ids {
                out.extend([MeterPos::Wire(id.0, false), MeterPos::Wire(id.0, true)]);
            }
        }
    }
    // Everything upstream reaches the output, and the output is the one
    // meter with two faces: clear the jack's meter and the panel's
    // together, so the same clip is never acknowledged twice.
    out.extend([MeterPos::Wire(MASTER_WIRE_KEY, false), MeterPos::MasterOut]);
    out
}
fn structured_canvas(
    cards: &[Card],
    w: f32,
    h: f32,
    scroll: f32,
    vertical: f32,
    route: crate::runtime::Route,
) -> Option<flow_canvas::Canvas> {
    if !cards.iter().any(|card| card.routing.is_some()) {
        return None;
    }
    let root = crate::runtime::flow(cards).ok()?;
    let shapes = cards
        .iter()
        .map(|card| (card.id.0, (card.inputs.count(), card.outputs.count())))
        .collect();
    Some(flow_canvas::Canvas::new(
        &root,
        [w, h],
        [scroll, vertical],
        &shapes,
        [route.input.count(), route.output.count()],
    ))
}
/// The canvas trip: a left grab on empty ground anchors the rack at the
/// press point, and the rack follows the pointer in both directions -
/// sideways along the wiring and up and down the glass - each clamped to
/// where the content actually overflows the window, so no trip can walk
/// the rack off its own edge. This is the canvas' only way to travel;
/// the wheel trims meters and nothing else.
fn canvas_drag(
    grab: [f32; 2],
    pointer: [f32; 2],
    started: (f32, f32),
    limits: (f32, f32),
) -> (f32, f32) {
    let dx = pointer[0] - grab[0];
    let dy = pointer[1] - grab[1];
    (
        (started.0 - dx).clamp(0.0, limits.0),
        (started.1 + dy).clamp(0.0, limits.1),
    )
}

/// The clearance from the window's foot up to the bottom of the canvas
/// band. Nothing is drawn down there - the rack's own words moved to the
/// title bar - so a card hanging below the band crosses only empty glass
/// before the drawable edge cuts it, and may be drawn whole and clipped.
const FOOT: f32 = 150.0;

fn geometry(groups: &[Vec<GuiLane>], w: f32, h: f32, scroll: f32, vertical: f32) -> Geometry {
    let top = h / 2.0 - 90.0;
    let bottom = -h / 2.0 + FOOT;
    let available = (top - bottom).max(112.0);
    let flow = (top + bottom) / 2.0;
    // Rows are branches: a stage's branches sit one above the other, while a
    // chain runs left to right through its own stage columns.
    let rows = groups.iter().map(Vec::len).max().unwrap_or(1);
    // Row spacing is a property of the rack, not of the window: 140 px of
    // air between branches always, and a rack taller than the glass runs
    // off the bottom clipped, reached by the left button's trip. Squeezing
    // the rows to fit predates the drag and buys nothing the drag does not
    // do better.
    let row_step = 140.0;
    let max_vertical = ((rows.saturating_sub(1)) as f32 * row_step + 112.0 - available).max(0.0);
    let left = -w / 2.0 + 90.0 - scroll;
    // The `IN` card owns the first column, so a chain starts one step right
    // of it; every card, and the `OUT` card after them all, stand one column
    // further along than they did when the rack's jack was a bare label.
    let in_x = left + 90.0 + CARD_WIDTH / 2.0;
    let first_column = in_x + COLUMN_STEP;
    let mut slots = Vec::new();
    let mut column = 0.0;
    for stage in groups {
        let height = stage.len().saturating_sub(1) as f32 * row_step + 112.0;
        let first = if height > available {
            top - 56.0 + vertical.clamp(0.0, max_vertical)
        } else {
            flow + (stage.len() - 1) as f32 * row_step / 2.0
        };
        let mut width = 1;
        for (row, lane) in stage.iter().enumerate() {
            width = width.max(lane.end);
            for (index, &id) in lane.ids.iter().enumerate() {
                slots.push(Slot {
                    id,
                    x: first_column + (column + lane.start as f32 + index as f32) * COLUMN_STEP,
                    y: first - row as f32 * row_step,
                });
            }
        }
        column += width as f32;
    }
    // The `OUT` card owns the next column whole: one step right of
    // whichever column reaches furthest, and on the flow line, since
    // nothing ever moves it. An empty rack stands it in the first column
    // after `IN`.
    let out_x = slots
        .iter()
        .map(|slot| slot.x)
        .reduce(f32::max)
        .map_or(first_column, |x| x + COLUMN_STEP);
    Geometry {
        input: Slot {
            id: INPUT_JACK,
            x: in_x,
            y: flow,
        },
        output: Slot {
            id: NodeId(MASTER_WIRE_KEY),
            x: out_x,
            y: flow,
        },
        slots,
        top,
        bottom,
        flow,
        max_vertical,
        band: Band {
            floor: apron_line(bottom, w),
            ceil: top,
        },
    }
}
/// The clearance from the foot's apron line down to the master meters' rail
/// row, mirroring the hint text's clearance above the card band: the same
/// 18 px of air, once keeping the cards off the words that teach the drag,
/// once keeping a clipped card off the rails, the markers they hold and the
/// `IN` and `OUT` standing beside them. The words used to own a row of
/// their own above the bars; when they moved onto the rails' line, that
/// row came off the apron and the card canvas grew by exactly its 24 px.
const HINT_CLEAR: f32 = 18.0;

/// The foot's apron line, in user space: everything the canvas draws below
/// it keeps the master meters' row to itself, so a card hanging off a short
/// window clips against the meters' row instead of walking across it.
/// `bottom` is the canvas band's bottom (`-h/2 + FOOT`), which is where both
/// the paint pass and [`visible`] have it.
fn apron_line(bottom: f32, w: f32) -> f32 {
    let fit = (w / 1000.0).clamp(0.45, 1.0);
    bottom - FOOT + 28.0 * fit + HINT_CLEAR
}

/// How far a master row's word stands inside the border, and how much air
/// it keeps from the rail it names. Unscaled, like the 13-unit word itself:
/// the row is read as furniture of the frame, not of the glass.
const METER_WORD_EDGE: f32 = 14.0;
const METER_WORD_AIR: f32 = 10.0;

/// The master rails' row: word, air, rail - measured inward from each
/// border, so the input rail is anchored at the left edge and the output's
/// at the right, each keeping the same margins whatever the window. Every
/// pixel the window gains is left standing in the channel between them,
/// which is the one stretch allowed to scale with the glass. The rails
/// share one half-width - the family's meter half, the measure wah and
/// phase cap theirs at - so the pair reads on one scale at every width,
/// and the centre line is a sill the rails bow to before crossing.
/// Returns the two rail centres and their shared half.
fn master_rails(w: f32, fit: f32, in_w: f32, out_w: f32) -> (f32, f32, f32) {
    let half =
        (165.0 * fit).min(w / 2.0 - METER_WORD_EDGE - in_w.max(out_w) - METER_WORD_AIR - 24.0);
    (
        -w / 2.0 + METER_WORD_EDGE + in_w + METER_WORD_AIR + half,
        w / 2.0 - METER_WORD_EDGE - out_w - METER_WORD_AIR - half,
        half,
    )
}

/// The canvas' clip band: everything the rack draws for the canvas lives
/// between `floor` (the apron line, where the master meters keep their row)
/// and `ceil` (the canvas band's top, where the toolbar's hint text keeps
/// its clearance). Frost sorts every draw by z before painting, so no mask
/// can clip a card yet spare a meter standing lower on the screen; the clip
/// is done at the source instead, and every shape asks the band first.
#[derive(Clone, Copy)]
struct Band {
    floor: f32,
    ceil: f32,
}

impl Band {
    /// The whole of any canvas: a band that releases every question, for
    /// the frames a test lays out without a window around them.
    #[cfg(test)]
    const WIDE: Band = Band {
        floor: -1.0e6,
        ceil: 1.0e6,
    };
    /// Whether any part of a shape of half-height `half` centred at `y`
    /// still stands on the glass. The clip culls only what the glass hides
    /// whole - a cable an inch past the edge, a card one pixel short of
    /// it, text half cut - everything that survives, even partly, draws.
    fn sees(&self, y: f32, half: f32) -> bool {
        y + half >= self.floor && y - half <= self.ceil
    }
    /// The stretch of a vertical line between two heights that survives.
    fn span(&self, from: f32, to: f32) -> Option<(f32, f32)> {
        let lo = from.min(to).max(self.floor);
        let hi = from.max(to).min(self.ceil);
        (lo <= hi).then_some((lo, hi))
    }
    /// A box's height after the clip, as (centre, half); `None` only when
    /// the box stands wholly outside the band.
    fn rect(&self, y: f32, half: f32) -> Option<(f32, f32)> {
        self.span(y - half, y + half)
            .map(|(lo, hi)| ((lo + hi) / 2.0, (hi - lo) / 2.0))
    }
}
/// The band as the canvas' clip stack takes it: a strip of the full
/// window width standing the band's whole height, in the rectangle's
/// centre-and-half form.
fn band_clip(band: Band, w: f32) -> (f32, f32, f32, f32) {
    (
        0.0,
        (band.floor + band.ceil) / 2.0,
        w / 2.0,
        (band.ceil - band.floor) / 2.0,
    )
}

/// The glass between the hint and the meters, pushed: the closure draws
/// under the band clip, popped on the way out. Glyphs and discs are the
/// two kinds the source-side cut cannot reach - a glyph line and a disc
/// have no box to answer `rect` with - and frost cuts them at the
/// scissor instead: the glass shears them to the pixels it still shows,
/// exactly as the rule demands. The clip can not leak past the call, so
/// no early return carries the band up into the toolbar or down onto
/// the master meters.
fn banded<T>(ctx: &mut Context, band: Band, draw: impl FnOnce(&mut Context) -> T) -> T {
    let (cx, cy, dx, dy) = band_clip(band, ctx.size().0);
    ctx.push_clip(cx, cy, dx, dy);
    let drawn = draw(ctx);
    ctx.pop_clip();
    drawn
}

fn visible(slot: &Slot, top: f32, bottom: f32, w: f32) -> bool {
    // Clipped, not culled: a card answers the clip band the same way every
    // shape on the canvas does - it draws (and keeps its wires) whenever
    // any part of it stands on the glass, and leaves only when the band
    // hides it whole. The trip's clamp no longer sees to the toolbar edge:
    // fixed 140 px rows mean the rack's top can be dragged past it, and
    // there the band cuts the card's face and wires to the surviving
    // height instead of deleting the card and the wires behind it. The
    // apron line owns the foot, exactly as before.
    slot.y - 56.0 <= top + 0.01
        && slot.y + 56.0 >= apron_line(bottom, w) - 0.01
        && slot.x + CARD_WIDTH / 2.0 >= -w / 2.0
        && slot.x - CARD_WIDTH / 2.0 <= w / 2.0
}
/// One of the two rings a fork draws on the trunk — where it fans out and
/// where it merges — seen as a drop target: its drawn point, plus one card
/// of its stage to anchor the placement. Any card will do — the ring belongs
/// to the fork and not to a lane — so long as it is not the dragged card,
/// which `place` removes before it looks for the anchor again.
#[derive(Clone, Copy)]
struct ForkMark {
    /// Centre of the adjacent wire insertion target, distinct from the ring.
    wire_target: Option<[f32; 2]>,
    scope: Option<usize>,
    anchor: NodeId,
    x: f32,
    y: f32,
    side: Side,
}

fn fork_drop_point(mark: &ForkMark) -> [f32; 2] {
    mark.wire_target.unwrap_or([
        mark.x
            + if mark.side == Side::Split {
                -(MIXER_RING + 18.0)
            } else {
                MIXER_RING + 18.0
            },
        mark.y,
    ])
}
/// The rings the canvas draws today, worked out from the same arithmetic:
/// two per parallel stage, standing where its lanes fan apart and where
/// they come back — every fork in the rack, however local, guards both of
/// its ends.
fn fork_marks(
    groups: &[Vec<GuiLane>],
    slots: &[Slot],
    flow: f32,
    drag: Option<NodeId>,
) -> Vec<ForkMark> {
    groups
        .iter()
        .filter(|stage| stage.len() > 1)
        .filter_map(|stage| {
            let anchor = stage
                .iter()
                .flat_map(|lane| lane.ids.iter())
                .copied()
                .find(|id| Some(*id) != drag)?;
            let slot_of = |id: NodeId| slots.iter().find(|slot| slot.id == id);
            // The stage's first column, the same arithmetic `stage_columns`
            // uses: each lane's head minus the columns it opens past.
            let base = stage
                .iter()
                .filter_map(|lane| {
                    slot_of(*lane.ids.first()?).map(|slot| slot.x - lane.start as f32 * COLUMN_STEP)
                })
                .min_by(|a, b| a.total_cmp(b))?;
            let width = stage_width(stage);
            // Only the outer rings are doors: a split or merge drop speaks
            // for the stage as a whole, and an interior ring belongs to one
            // lane's opening, not to a fork the drop would build.
            let marks = stage_rings(stage)
                .into_iter()
                .filter(|(boundary, _)| *boundary == 0 || *boundary == width)
                .map(|(boundary, _)| ForkMark {
                    wire_target: None,
                    scope: None,
                    anchor,
                    x: ring_x(base, boundary, width),
                    y: flow,
                    side: if boundary == 0 {
                        Side::Split
                    } else {
                        Side::Join
                    },
                })
                .collect::<Vec<_>>();
            (!marks.is_empty()).then_some(marks)
        })
        .collect::<Vec<_>>()
        .into_iter()
        .flatten()
        .collect()
}
/// Prefer the source meter for a direct meter-to-meter connection.
fn wire_gaps(
    groups: &[Vec<GuiLane>],
    frame: &Geometry,
    open: impl Fn(u64, bool) -> bool,
) -> Vec<WireGap> {
    let mut gaps = Vec::new();
    let slot = |id: NodeId| frame.slots.iter().find(|slot| slot.id == id);
    if open(INPUT_JACK.0, true) {
        gaps.push(meter_gap(wire_box_x(frame.input.x, true), frame.flow, true));
    }
    let mut previous = Some(&frame.input);
    for stage in groups {
        for lane in stage {
            let mut source = if stage.len() == 1 { previous } else { None };
            for id in &lane.ids {
                let Some(card) = slot(*id) else {
                    continue;
                };
                if open(id.0, false) {
                    gaps.push(
                        if let Some(source) = source.filter(|s| (s.y - card.y).abs() < 0.5) {
                            meter_gap(wire_box_x(source.x, true), card.y, true)
                        } else {
                            meter_gap(wire_box_x(card.x, false), card.y, false)
                        },
                    );
                }
                if open(id.0, true) {
                    gaps.push(meter_gap(wire_box_x(card.x, true), card.y, true));
                }
                source = Some(card);
            }
        }
        previous = if stage.len() == 1 {
            stage[0].ids.last().and_then(|id| slot(*id))
        } else {
            None
        };
    }
    if open(MASTER_WIRE_KEY, false) {
        gaps.push(if let Some(source) = previous {
            meter_gap(wire_box_x(source.x, true), frame.flow, true)
        } else {
            meter_gap(wire_box_x(frame.output.x, false), frame.flow, false)
        });
    }
    gaps
}

/// One stretch of wire leaving a card toward the next card of its lane,
/// seen as a drop zone: the shoulder of a lane's own run. A card held
/// above or below that shoulder joins the lane's parallel, bracketed by
/// the same split and merge that guard the run it was aimed at.
#[derive(Clone, Copy)]
struct WireRun {
    card: NodeId,
    to: NodeId,
    x0: f32,
    x1: f32,
    y: f32,
    /// What the stretch carries where no circle stands on it: the width the
    /// jack at its head hands out. `None` when the run's builder cannot name
    /// that jack, which leaves an aim on it promising no width rather than
    /// guessing one.
    width: Option<Channels>,
}

/// The width of the wire that leaves each node: every card's own output, and
/// the rack's `IN` handing out what its input carries. A run reads its width
/// out of this, so an aim at the wire can be answered with the width the
/// wire really has.
fn hands_out(cards: &[Card], input: Channels) -> std::collections::BTreeMap<NodeId, Channels> {
    let mut jacks = std::collections::BTreeMap::new();
    jacks.insert(INPUT_JACK, input);
    jacks.extend(cards.iter().map(|card| (card.id, card.outputs)));
    jacks
}

/// Every adjacent pair of a lane's cards offers one run — the wire that
/// leaves the first card's edge and reaches the next. Pairs that include
/// the dragged card are skipped: its own stub is not a landing.
///
/// The `IN` and `OUT` cards end the chain like any other card, so the wire
/// from `IN` to the head card and the one from the tail card to `OUT` are
/// runs too. A stage that forks has no single head or tail, and there the
/// rings carry the drop, so those stretches offer no run.
fn wire_runs(
    groups: &[Vec<GuiLane>],
    frame: &Geometry,
    drag: Option<NodeId>,
    jacks: &std::collections::BTreeMap<NodeId, Channels>,
) -> Vec<WireRun> {
    // Every run starts at a card or at the rack's `IN`, and either one is a
    // jack [`hands_out`] names, so a run without a width is a run nobody can
    // promise one for: it offers no landing.
    let width = |from: NodeId| jacks.get(&from).copied();
    let mut runs = Vec::new();
    let slot_of = |id: NodeId| frame.slots.iter().find(|slot| slot.id == id);
    let end = |stage: &Vec<GuiLane>, first: bool| -> Option<NodeId> {
        if stage.len() != 1 {
            return None;
        }
        let lane = stage.first()?;
        if first {
            lane.ids.first().copied()
        } else {
            lane.ids.last().copied()
        }
    };
    if groups.is_empty() {
        // An empty rack draws the one wire that joins its two ends, and that
        // wire is a gap like any other: it is where a rack's first plugin
        // lands. It hangs on the `OUT` card's lead, because that is the end
        // the chain grows from.
        return vec![WireRun {
            card: INPUT_JACK,
            to: NodeId(MASTER_WIRE_KEY),
            x0: frame.input.x + CARD_WIDTH / 2.0,
            x1: frame.output.x - CARD_WIDTH / 2.0,
            y: frame.flow,
            width: width(INPUT_JACK),
        }];
    }
    let head = groups.first().and_then(|stage| end(stage, true));
    let tail = groups.last().and_then(|stage| end(stage, false));

    if let Some(to) = head.filter(|id| Some(*id) != drag).and_then(slot_of) {
        runs.push(WireRun {
            card: INPUT_JACK,
            to: to.id,
            x0: frame.input.x + CARD_WIDTH / 2.0,
            x1: to.x - CARD_WIDTH / 2.0,
            y: to.y,
            width: width(INPUT_JACK),
        });
    }
    for lane in groups.iter().flat_map(|stage| stage.iter()) {
        for pair in lane.ids.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if Some(a) == drag || Some(b) == drag {
                continue;
            }
            let (Some(a_slot), Some(b_slot)) = (slot_of(a), slot_of(b)) else {
                continue;
            };
            runs.push(WireRun {
                card: a,
                to: b,
                x0: a_slot.x + CARD_WIDTH / 2.0,
                x1: b_slot.x - CARD_WIDTH / 2.0,
                y: a_slot.y,
                width: width(a),
            });
        }
    }
    if let Some(from) = tail.filter(|id| Some(*id) != drag).and_then(slot_of) {
        runs.push(WireRun {
            card: from.id,
            to: NodeId(MASTER_WIRE_KEY),
            x0: from.x + CARD_WIDTH / 2.0,
            x1: frame.output.x - CARD_WIDTH / 2.0,
            y: from.y,
            width: width(from.id),
        });
    }
    runs
}
fn serial_drop_point(target: &Target, slot: &Slot, runs: &[WireRun]) -> [f32; 2] {
    if let Some(run) = runs.iter().find(|run| match target.side {
        Side::Right => run.card == target.card,
        Side::Left => run.to == target.card,
        _ => false,
    }) {
        [(run.x0 + run.x1) / 2.0, run.y]
    } else {
        [
            slot.x
                + if target.side == Side::Left {
                    -106.0
                } else {
                    106.0
                },
            slot.y,
        ]
    }
}
/// A wire carrying a conversion is two landings, not one — whichever wire
/// it is.
///
/// Wherever the graph needs a width change it draws a circle, and the circle
/// cuts its wire in two: left of it the wire carries what the conversion
/// takes in, right of it what it hands out. A card landing on one side or
/// the other is handed that side of the wire, which is why the circle has to
/// be aimed at rather than flown over — a card that takes the wider side
/// pushes the conversion after it, a card that takes the narrower side pulls
/// it before. This holds for every wire the rack draws: the one from the
/// `IN` jack to the head card, the ones between neighbours, the one from
/// the tail card to the `OUT` jack, and the single wire of an empty rack.
/// None of them carries a rule of its own; a head wire is split exactly as
/// a tail wire is, by the one circle standing on it.
///
/// So the pointer's side of the circle decides which of the two the pick was
/// aimed at, and the width that side hands over comes back with it, to be held
/// against the plugin once the plugin is known. A plugin's own widths are only
/// readable off a live instance, and while the pointer is still flying over the
/// rack all the rack is offered is a file path, so the aim cannot be coloured
/// ahead of the drop the way a card's face can be; it is honoured by answering
/// it instead, and an aim the plugin cannot fill is refused in the rack's own
/// line of words, which is [`crate::runtime::WidthConflict`]'s. The graph decides where a
/// conversion may be born, so one half of a populated chain's circle is often
/// an aim the engine can never satisfy — mid-chain the wire before a card is
/// what the card ahead of it settled on, and no landing beside that circle
/// moves it. That half keeps its bar and its label all the same, and answers
/// with the refusal, because the wire really does carry that width and the
/// operator really did aim at it.
///
/// A run with no circle on it — or with more than one, which the serial
/// layout never draws but no rule forbids — keeps the single landing it
/// always had, and carries the width the wire itself has; a vertical circle
/// is a mixer's riser and belongs to no wire this function may cut.
fn chain_split(
    target: &Target,
    mouse: Option<[f32; 2]>,
    runs: &[WireRun],
    marks: &[WidthMark],
    offsets: &std::collections::BTreeMap<NodeId, f32>,
) -> Option<(Channels, [f32; 2])> {
    let [x, _] = mouse?;
    // The wire the target lands beside, found exactly the way
    // [`serial_drop_point`] finds its wire: a card landing on a serial slot
    // runs along the wire that ends at it (`Before`) or starts at it
    // (`After`). The empty rack's wire answers to the same lookup, since its
    // run ends at the master wire the target names.
    let run = runs.iter().find(|run| match target.side {
        Side::Right => run.card == target.card,
        Side::Left => run.to == target.card,
        _ => false,
    })?;
    // The one conversion standing on that wire, where the operator parked
    // it: seated at the wire's height, its centre between the run's ends. A
    // wire with no circle on it, or more than one, is the single landing it
    // always was.
    let mut straddling = marks.iter().filter(|mark| {
        !mark.vertical
            && (mark.cross - run.y).abs() < 1.0
            && run.x0 < mark.centre(offsets)[0]
            && mark.centre(offsets)[0] < run.x1
    });
    let Some(mark) = straddling.next() else {
        // No circle stands on this wire, so it carries one width from end to
        // end and there are no halves to choose between: the landing is the
        // middle of the run, as it always was, and what it promises is what
        // the wire carries. An aim along a mono lane is therefore answered by
        // a card that can take mono — not by whatever width the plugin
        // happens to open with, which is how a door that knows mono came to
        // be refused for a wire that was offering it.
        return run
            .width
            .map(|width| (width, [(run.x0 + run.x1) / 2.0, run.y]));
    };
    if straddling.next().is_some() {
        return None;
    }
    let (before, after) = (
        Channels::new(mark.inputs as u8)?,
        Channels::new(mark.outputs as u8)?,
    );
    // A circle is only ever seated clear of both ends of the wire it rides —
    // its seat stops at the stub boxes, and its click area stops short of
    // that — so each half has wire of its own left to aim at and to stand a
    // bar in, however far its circle has been dragged.
    let at = mark.centre(offsets)[0];
    Some(if x < at {
        (before, [(run.x0 + at) / 2.0, run.y])
    } else {
        (after, [(at + run.x1) / 2.0, run.y])
    })
}
fn parallel_drop_point(
    target: &Target,
    slot: &Slot,
    slots: &[Slot],
    targets: Option<&crate::layout::DropTargets>,
) -> [f32; 2] {
    let point = |target: &Target| {
        slots
            .iter()
            .find(|slot| slot.id == target.card)
            .map(|slot| {
                [
                    slot.x,
                    slot.y
                        + if target.side == Side::Above {
                            50.0
                        } else {
                            -50.0
                        },
                ]
            })
    };
    let peers = targets
        .map(|targets| targets.equivalents(*target))
        .unwrap_or(&[]);
    let points = peers
        .iter()
        .filter(|target| matches!(target.side, Side::Above | Side::Below))
        .filter_map(point)
        .collect::<Vec<_>>();
    if points.is_empty() {
        [
            slot.x,
            slot.y
                + if target.side == Side::Above {
                    50.0
                } else {
                    -50.0
                },
        ]
    } else {
        [
            points.iter().map(|p| p[0]).sum::<f32>() / points.len() as f32,
            points.iter().map(|p| p[1]).sum::<f32>() / points.len() as f32,
        ]
    }
}
/// Everything the wire space offers as a landing besides the card faces:
/// the rings of every fork, and the shoulder of every lane's run.
#[derive(Default)]
struct DropZones<'a> {
    joins: &'a [ForkMark],
    runs: &'a [WireRun],
}
fn target_at(
    mouse: Option<[f32; 2]>,
    slots: &[Slot],
    moving: Option<NodeId>,
    zones: &DropZones,
    top: f32,
    bottom: f32,
    w: f32,
) -> Option<Target> {
    let [x, y] = mouse?;
    if y > top || y < bottom {
        return None;
    }
    // Releasing on the original card is a cancellation, never a request
    // to edit whichever neighbour happens to be nearest after excluding it.
    if slots
        .iter()
        .any(|slot| Some(slot.id) == moving && hit(mouse, slot.x, slot.y, CARD_WIDTH / 2.0, 56.0))
    {
        return None;
    }

    // A direct serial cable is one insertion slot, regardless of which
    // endpoint is nearer. Canonicalize it as After(source).
    if let Some(run) = zones
        .runs
        .iter()
        .find(|run| run.x0 <= x && x <= run.x1 && (y - run.y).abs() <= 14.0)
    {
        return Some(Target {
            scope: None,
            card: if run.card == INPUT_JACK {
                run.to
            } else {
                run.card
            },
            side: if run.card == INPUT_JACK {
                Side::Left
            } else {
                Side::Right
            },
        });
    }

    // A point on a card's face is the loudest intent there is. Held low on
    // the face the lane claims the drop — chain into it, head or not; held
    // high, up or down and clear of the middle, it asks for a fork of its
    // own around that one column. The rings sit out in the wire space
    // between stages, so the face is consulted first and a graze of a
    // lane's corner stays inside its lane.
    if let Some(slot) = slots
        .iter()
        .filter(|slot| Some(slot.id) != moving && visible(slot, top, bottom, w))
        .filter(|slot| (x - slot.x).abs() <= CARD_WIDTH / 2.0 && (y - slot.y).abs() <= 35.0)
        .min_by(|a, b| {
            ((x - a.x).powi(2) + (y - a.y).powi(2))
                .total_cmp(&((x - b.x).powi(2) + (y - b.y).powi(2)))
        })
    {
        let dx = x - slot.x;
        let dy = y - slot.y;
        let side = if dy.abs() >= 14.0 && dy.abs() > dx.abs() {
            if dy > 0.0 { Side::Above } else { Side::Below }
        } else if dx < 0.0 {
            Side::Left
        } else {
            Side::Right
        };
        return Some(Target {
            scope: None,
            card: slot.id,
            side,
        });
    }
    // Directly under a card's column, in the gap between the faces, the
    // pull reads like the high face did: a fork of its own around that
    // one card's column, opening above or below the card it hangs under.
    if let Some(slot) = slots
        .iter()
        .filter(|slot| Some(slot.id) != moving && visible(slot, top, bottom, w))
        .filter(|slot| {
            let dx = (x - slot.x).abs();
            let dy = (y - slot.y).abs();
            dx <= CARD_WIDTH / 2.0 && dy > 35.0 && dy <= 76.0
        })
        .min_by(|a, b| {
            (y - a.y)
                .abs()
                .total_cmp(&(y - b.y).abs())
                .then((x - a.x).abs().total_cmp(&(x - b.x).abs()))
        })
    {
        let dy = y - slot.y;
        return Some(Target {
            scope: None,
            card: slot.id,
            side: if dy > 0.0 { Side::Above } else { Side::Below },
        });
    }
    // Whole-fork insertions belong to the wire before the split or after
    // the join. Ring centres are explicitly excluded from drag editing.
    if zones
        .joins
        .iter()
        .any(|mark| (x - mark.x).powi(2) + (y - mark.y).powi(2) <= (MIXER_RING + 1.0).powi(2))
    {
        return None;
    }
    if let Some(mark) = zones
        .joins
        .iter()
        .filter(|mark| {
            let [tx, ty] = fork_drop_point(mark);
            tx + 16.0 >= -w / 2.0
                && tx - 16.0 <= w / 2.0
                && (x - tx).abs() <= 16.0
                && (y - ty).abs() <= 18.0
        })
        .min_by(|a, b| {
            let a = fork_drop_point(a);
            let b = fork_drop_point(b);
            ((x - a[0]).powi(2) + (y - a[1]).powi(2))
                .total_cmp(&((x - b[0]).powi(2) + (y - b[1]).powi(2)))
        })
    {
        return Some(Target {
            scope: mark.scope,
            card: mark.anchor,
            side: mark.side,
        });
    }
    // Between two cards of one lane the wire runs with room above and
    // below it: a card held by that shoulder reaches for the whole lane's
    // parallel — the split opens before the run and the join closes after
    // it — while a card held level with the wire chains straight through.
    if let Some(run) = zones.runs.iter().find(|run| {
        run.x0 <= x && x <= run.x1 && (y - run.y).abs() > 14.0 && (y - run.y).abs() <= 50.0
    }) {
        // The empty rack has one lane and no card to bracket a parallel
        // around, so a card held by its shoulder wants the same thing a card
        // held level with it does: to join the chain.
        let rack_only = run.card == INPUT_JACK && run.to.0 == MASTER_WIRE_KEY;
        return Some(Target {
            scope: None,
            card: if run.card == INPUT_JACK {
                run.to
            } else {
                run.card
            },
            side: if rack_only {
                Side::Left
            } else if y > run.y {
                Side::Above
            } else {
                Side::Below
            },
        });
    }
    let slot = slots
        .iter()
        .filter(|slot| Some(slot.id) != moving && visible(slot, top, bottom, w))
        .min_by(|a, b| {
            ((x - a.x).powi(2) + (y - a.y).powi(2))
                .total_cmp(&((x - b.x).powi(2) + (y - b.y).powi(2)))
        })?;
    let dx = x - slot.x;
    let dy = y - slot.y;
    if dx.abs() > CARD_WIDTH / 2.0 + 96.0 || dy.abs() > 140.0 {
        return None;
    }
    // In the wire space a fork's two rings sit on the trunk, so whichever
    // way the pull dominates decides: a vertical pull opens a parallel
    // lane beside the nearest card, a horizontal one chains into its lane.
    let side = if dy.abs() > dx.abs() && dy.abs() > 12.0 {
        if dy > 0.0 { Side::Above } else { Side::Below }
    } else if dx < 0.0 {
        Side::Left
    } else {
        Side::Right
    };
    Some(Target {
        scope: None,
        card: slot.id,
        side,
    })
}

/// A drop on either of a fork's rings belongs to the whole stage, not to
/// one lane, so its preview spans the fork too: the surviving head card of
/// every lane — while the ring is being drawn, that is every lane — so the
/// tick can stretch across all of them instead of marking one wire.
#[cfg(test)]
fn fork_lanes(
    stages: &[Vec<GuiLane>],
    drag: Option<NodeId>,
    target: &Target,
) -> Option<Vec<NodeId>> {
    if target.side != Side::Split && target.side != Side::Join {
        return None;
    }
    let stage = stages
        .iter()
        .find(|stage| stage.iter().any(|lane| lane.ids.contains(&target.card)))?;
    let heads: Vec<NodeId> = stage
        .iter()
        .filter_map(|lane| lane.ids.iter().copied().find(|id| Some(*id) != drag))
        .collect();
    (heads.len() > 1).then_some(heads)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
/// The canvas, from the rack it draws.
///
/// Both doors fill the same fields. What differs is where the rack came from and
/// whether anything above this canvas will speak for it: `run` builds a runtime out
/// of this machine's settings file and owns the window, so the window's caption is
/// the rack's mouth. A rack standing in a host is handed the rack its body already
/// made — its roster came from the host's state or from a card dropped on this
/// canvas — and there is no caption of ours to write on, which is what `hosted` is
/// the switch for. See [`RackUi::hosted`] for what the two mouths do differently.
pub(crate) fn canvas(
    rack: crate::body::Main,
    next_id: u64,
    loader: Loader,
    hosted: bool,
    panel_window: PanelWindow,
) -> RackUi {
    let font: Arc<[u8]> =
        Arc::from(include_bytes!("../../assets/fonts/FiraCode-VariableFont_wght.ttf").as_slice());
    let icons = nice_common::fonts::icon_font();
    RackUi {
        ui_load: Default::default(),
        ui_window: None,
        ui_monitor: None,
        ui_occluded: false,
        drop_cache: None,
        host_profile: host_profile::HostProfile::from_env(),
        rack,
        loader,
        font,
        icons,
        settings: None,
        settings_page: false,
        settings_scope: PageScope::All,
        pressed: false,
        pressed_right: false,
        pressed_middle: false,
        drag: None,
        scroll: 0.0,
        drops: VecDeque::new(),
        external_drag: false,
        vertical: 0.0,
        choosing: None,
        dropdown_scroll: 0.0,
        dropdown_drag: false,
        next_id,
        input: PeakMeter::latching(now()),
        output: PeakMeter::latching(now()),
        wire_meters: Default::default(),
        timing_meters: Default::default(),
        solver_asked: None,
        ledger_solver: None,
        ledger_ring: None,
        xruns: None,
        gain_drag: None,
        gain_edit: None,
        gain_click: GainClick::default(),
        meter_click: GainClick::default(),
        gain_input: frost::TextInput::default().with_kind(frost::InputKind::SignedNumber),
        surg_page: false,
        surg_aim: false,
        surg_draft: crate::surg::Program::default(),
        surg_esc: false,
        pan: None,
        empty_click: None,
        size: None,
        windows: Default::default(),
        render_paint: Default::default(),
        overlay: None,
        frames: Default::default(),
        panel_window,
        parameter_scroll: 0.0,
        press_origin: None,
        moved: false,
        mark_drag: None,
        mark_offsets: Default::default(),
        history: Default::default(),
        replaying: false,
        history_chord: Default::default(),
        history_pending: Default::default(),
        replay_pointer: Default::default(),
        saver: nice_common::presets::Saver::new("nice-rack-presets.ron"),
        compare: Default::default(),
        was_space: false,
        save_hot: false,
        load_hot: false,
        hosted,
    }
}

/// The canvas size a rack opens on when nothing has said otherwise.
///
/// Both doors start here, and it is a canvas size rather than a window frame: a rack
/// standing in a host is offered this rectangle for its panel, and must not inherit
/// the size this machine's window happened to be dragged to last — that number
/// belongs to whoever owns the frame, and a rack in a DAW is being handed a rectangle
/// to draw cards in, not somebody's old desktop position.
pub(crate) const START_SIZE: [u32; 2] = [1040, 580];

/// The line the hosted toolbar's icons are drawn on, and everything beside it
/// answers to: `y` in the canvas's own space, origin centred and pointing up.
/// One definition because the status sentence sits under the icons — two
/// numbers that must move together or the rack's own ink walks over itself.
/// A card's editor window is no longer one of the things that answers to it:
/// those windows stand on the desktop, not on this canvas.
fn toolbar_line(h: f32) -> f32 {
    h / 2.0 - 32.0
}

/// The picture behind every control: a backdrop the cards are painted onto.
///
/// A function rather than a line inside `run` because a host is handed the scene
/// before the panel exists — nice-plugin builds the window around the two together —
/// and a rack in a host must open on the same backdrop the standalone opens on, not
/// on one invented for it.
pub(crate) fn backdrop() -> Scene {
    Scene::new(SceneNode {
        shape: Some(Shape::Background {
            color: style::BACKDROP,
        }),
        ..Default::default()
    })
}

pub fn run(
    mut loader: impl FnMut(&Path) -> Result<Entry, String> + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    let (settings, warning) = Settings::load();
    let size = settings
        .window
        .map(|window| [window.width as u32, window.height as u32])
        .unwrap_or(START_SIZE);
    let mut cards = Vec::new();
    let mut states = std::collections::BTreeMap::new();
    let mut next_id = 1;
    for saved in &settings.preferences.plugins {
        if saved.id == 0 || saved.id > 1_000_000 || cards.iter().any(|c: &Card| c.id.0 == saved.id)
        {
            return Err("Invalid or duplicate saved plugin instance ID".into());
        }
        let entry = loader(&saved.path)
            .map_err(|e| format!("Could not restore '{}': {e}", saved.path.display()))?;
        let mut card = Card::new(
            NodeId(saved.id),
            saved.path.clone(),
            entry,
            saved.class.clone(),
            saved.name.clone(),
            saved.width.and_then(Channels::new),
        )?;
        // A card saved at one width and coming back at another — the plugin
        // behind it no longer offering the bus the rack put it on — stops the
        // restore in words. The chain's wires were cut for the width that
        // card carried; rebuilding the rack around whatever the plugin
        // prefers now would be rewiring, and a silent one.
        if let Some(width) = saved.width
            && card.inputs.count() != width as usize
        {
            return Err(format!(
                "Could not restore '{}': {} no longer carries {width} channels on its main input",
                saved.path.display(),
                card.name,
            )
            .into());
        }
        card.stage = saved.stage;
        card.branch = saved.branch;
        card.span = saved.span;
        cards.push(card);
        if let Some(bytes) = &saved.state {
            states.insert(NodeId(saved.id), bytes.clone());
        }
        next_id = next_id.max(saved.id + 2);
    }
    if let Some(root) = settings
        .preferences
        .plugins
        .iter()
        .find_map(|saved| saved.routing.clone())
    {
        root.validate()?;
        let expected = cards
            .iter()
            .map(|c| c.id.0)
            .collect::<std::collections::BTreeSet<_>>();
        if root
            .ids()
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            != expected
        {
            return Err("Saved routing does not match the plugin roster".into());
        }
        // The expression is the rack's one true statement of its wiring; the
        // card list and its stage keys are an older, second statement of the
        // same fact, and the two agree only because every on-screen edit
        // arranges the list from the expression. A file repaired outside the
        // rack is free to hold them as a contradiction — and a rack that
        // trusted both would walk clicks in the list's order while its sound
        // ran the expression's, so a clip acknowledged on Echo would clear
        // nothing on the Tuner it feeds. Arrange the list from the
        // expression, as every edit does, so the first frame, the engine, the
        // acknowledgement walk and the render stack all read one order.
        cards = crate::runtime::arrange_flow(cards, root)?;
    }
    // Import an unambiguous legacy layout before the first frame, so the
    // diagram and drag targets do not switch representations after one edit.
    if cards.iter().all(|card| card.routing.is_none())
        && let Ok(root) = crate::runtime::flow(&cards)
    {
        let root = Arc::new(root);
        for card in &mut cards {
            card.routing = Some(root.clone());
        }
    }
    let mut runtime = Runtime::new(settings);
    runtime.restore(cards, states);
    runtime.persistence_path = Some(Settings::path());
    if let Some(warning) = warning {
        runtime.message = warning;
    }
    let ui = canvas(
        crate::body::Main::new(runtime),
        next_id,
        Box::new(loader),
        false,
        // A window this process owns is not a window to lend: the standalone
        // opens card editors in winit frames of its own, through `Windows`.
        // The door exists so the canvas has one answer, not two code paths
        // for asking whether there is a window behind it.
        Arc::new(|| None),
    );
    #[cfg(target_os = "macos")]
    nice_common::activate_standalone();
    frost::run_configured(
        backdrop(),
        ui,
        frost::Config {
            // The default depth, after trying `frame_latency: 1` for
            // presentation latency: with vsync on, a depth-1 chain waits on
            // the display inside `present` every frame — and during a border
            // drag that wait happens inside the drag pump's own message
            // handling, on the thread the pump needs to move the window. The
            // extra buffer trades one frame of mouse-to-photon latency for a
            // UI thread free to keep up with the drag.
            frame_latency: 2,
            window_size: Some(size),
            escape_exits: false,
            close_exits: false,
            ..Default::default()
        },
    )
}
impl RackUi {
    /// Compute semantic equivalence only when the graph or dragged ID changes;
    /// pointer movement and scrolling reuse the cached target identities.
    fn canonical_drop(
        &mut self,
        rack: &mut Runtime,
        target: Option<Target>,
        moving: Option<NodeId>,
    ) -> Option<Target> {
        let target = target?;
        // A rack end is not a card, so there is no roster to judge it
        // against: the empty rack's wire has exactly one answer and it is the
        // one already aimed at.
        if target.card == INPUT_JACK || target.card.0 == MASTER_WIRE_KEY {
            return Some(target);
        }
        let root = crate::runtime::flow(&rack.cards).ok()?;
        let moving = moving.map(|id| id.0);
        if self
            .drop_cache
            .as_ref()
            .is_none_or(|cache| cache.root != root || cache.moving != moving)
        {
            let targets = crate::layout::DropTargets::new(&root, moving);
            self.drop_cache = Some(DropCache {
                root,
                moving,
                targets,
            });
        }
        self.drop_cache.as_ref()?.targets.canonical(target)
    }
    fn add(&mut self, rack: &mut Runtime, choosing: Choosing, index: usize) {
        if rack.cards.len() >= 64 {
            rack.message = "The first rack version supports at most 64 plugins".into();
            return;
        }
        let descriptor = &choosing.descriptors[index];
        match Card::new(
            crate::routing::NodeId(self.next_id),
            choosing.path,
            choosing.entry,
            descriptor.id.clone(),
            descriptor.name.clone(),
            choosing.want,
        ) {
            Ok(card) => {
                // Everything the rack can promise at the drop, it asks the
                // plugin for first: an aim at a wire hands the card that
                // wire's width, and a plugin with a bus of that width on its
                // list puts it on, so a door built for the console pair comes
                // down to a mono lane wearing mono.
                self.next_id += 2;
                let id = card.id;
                let mut cards = rack.cards.clone();
                cards.push(card);
                let seated = match choosing.placement {
                    Some(target) => crate::runtime::arrange(cards, id, target),
                    None => Ok(cards),
                };
                match seated {
                    Ok(cards) => self.seat(rack, cards),
                    Err(error) => rack.message = error,
                }
            }
            Err(error) => rack.message = error,
        }
    }
    /// Puts an arrangement in the rack once the graph has agreed to run it.
    /// A drop and a drag both come through here, because a card moved inside
    /// the rack is a card arriving on a new wire like any other: the engine is
    /// asked what it can wire, and it is the engine that answers. Where it can
    /// hand the cards their wires it does; where it can hand them by folding a
    /// wire to the width a card asks for, it seats the arrangement that way and
    /// says so, because the fold is a node on the wire and the operator is
    /// owed the word about a thing they can now see drawn on it; and where
    /// neither answers, the operator hears the engine's own sentence with the
    /// offending card's name in it and the rack keeps the arrangement it already
    /// had — a refused gesture never leaves a card sitting in the rack with
    /// nothing to hook to it.
    fn seat(&mut self, rack: &mut Runtime, cards: Vec<Card>) {
        let route = rack.route();
        match crate::runtime::seat(cards, route) {
            Ok((cards, folds)) => {
                let said = crate::runtime::folded(&cards, &folds);
                if self.edit(rack, cards) && !said.is_empty() {
                    rack.message = said;
                }
            }
            Err(error) => rack.message = error,
        }
    }
    /// Writes a wire's trim wherever that trim lives: the meter's own copy,
    /// which is what the white line draws and the tick loop re-states, the
    /// engine's slot table, which is what the audio path actually applies, and
    /// the rack's record, which is what a resumed rack opens with. A card that
    /// is no longer on the canvas has no meter to write, so all three are
    /// written on one call and none of them is trusted alone, because the
    /// readout shows a single value and this is what makes it true. The dB→linear
    /// conversion is the one the tick loop uses, so the two paths can never
    /// drift apart.
    fn set_trim(&mut self, rack: &mut Runtime, id: u64, side: bool, gain_db: f32) {
        self.maybe_depart(rack);
        // Read first, then write: a step is the pair, and the value being
        // replaced is the half that no longer exists by the time the write is
        // done. A trim the rack never held for this wire starts at unity,
        // which is what the meter is born at and what the saved rack says.
        let from = rack.trim(id, side).unwrap_or_default();
        if let Some(wire) = self.wire_meters.get_mut(&(id, side)) {
            wire.gain_db = gain_db;
        }
        // The rack owns the number and the engine's slot it lands on; the
        // canvas keeps only its own mirror, which is what the white line and the
        // typed number are drawn from.
        rack.set_trim(id, side, gain_db);
        let step = crate::history::RackStep::Trim {
            name: self.owner_name(rack, id),
            id,
            side,
            from,
            to: gain_db,
        };
        self.record(step);
    }
    /// Open or close one wire. The canvas' mirror is what draws the amber stub
    /// and the gap in the wire; the rack's record and the engine's slot table are
    /// both written by [`Runtime::set_open_circuit`], which is what actually
    /// stops the audio and what a chain rebuilt five minutes from now will be
    /// restated from.
    ///
    /// A break is not a trim at zero: the meter on the source side of the break
    /// keeps measuring what arrives at it, so a card that is switched off still
    /// reads as alive, which is the whole difference between a wire that is
    /// unplugged and an amplifier that is turned down.
    fn set_open_circuit(&mut self, rack: &mut Runtime, id: u64, side: bool, open: bool) {
        self.maybe_depart(rack);
        let from = rack.open_circuit(id, side);
        if let Some(wire) = self.wire_meters.get_mut(&(id, side)) {
            wire.open_circuit = open;
        }
        rack.set_open_circuit(id, side, open);
        let step = crate::history::RackStep::Circuit {
            name: self.owner_name(rack, id),
            id,
            side,
            from,
            to: open,
        };
        self.record(step);
    }
    /// Say that the operator just did something that Ctrl-Z can take back.
    ///
    /// Every writer ends here rather than at its own call site, for the reason
    /// on the `history` field: the same trim is written by a drag, by a click,
    /// by a typed number and by the history itself, and only the setter knows
    /// that all four just happened. The one thing this never does is write
    /// while the history is being applied — an undo that records itself is an
    /// undo that can undo itself, and the rack would spend the keystroke
    /// putting its own undo back.
    fn record(&mut self, step: crate::history::RackStep) {
        if self.replaying {
            return;
        }
        self.history.record_control(step, self.gain_drag.is_some());
    }
    /// Who owns one wire, in the words the status line uses. The two runs that
    /// hang on a jack rather than a card are named for the jack, because there
    /// is no card to point at; a card that has left the rack still has an entry
    /// in the trim and switch maps, and its wire's step keeps the name of
    /// whatever the rack can still see, so the line the history shows is never
    /// empty even when it has to be vague.
    fn owner_name(&self, rack: &Runtime, id: u64) -> String {
        if id == MASTER_WIRE_KEY {
            return "Output".into();
        }
        if id == INPUT_JACK.0 {
            return "Input".into();
        }
        rack.cards
            .iter()
            .find(|card| card.id.0 == id)
            .map(|card| short(&card.name, 20))
            .unwrap_or_else(|| "card".into())
    }
    /// The roster door, with the history standing in it.
    ///
    /// `Runtime::edit` is the only way the rack's card list changes, and it
    /// answers yes or no: it refuses while the audio engine is still busy with
    /// the last edit, and it refuses a roster that does not fit the jacks. Only
    /// a yes is worth a step, since a step the rack refused would put something
    /// in the history that never happened — and the operator would meet it on
    /// the first Ctrl-Z, which is exactly when a history has to be true.
    fn edit(&mut self, rack: &mut Runtime, cards: Vec<Card>) -> bool {
        self.maybe_depart(rack);
        let before = rack.cards.clone();
        if !rack.edit(cards.clone()) {
            return false;
        }
        let step = crate::history::RackStep::Roster {
            before,
            after: cards,
        };
        self.record(step);
        true
    }
    /// Read a preset's picture and put it on the rack — the family's load,
    /// told the rack's way. The picture goes on through
    /// [`Runtime::wear_picture`], with the file's byte-states as the last word,
    /// and this window then repaints the meters its gestures draw from. The
    /// undo stack goes with the road travelled: the preset just worn is the
    /// new beginning, and Ctrl-Z does not walk back through a load. A
    /// picture this rack cannot wear — numbers meant for a parameter panel,
    /// or a document it cannot parse — answers as the load list's `Default`
    /// row does, because a reset is the only honest thing left to apply; a
    /// roster the plugins or the jacks refuse is refused outright, with the
    /// reason in the message line and the rack untouched. A load is never
    /// half-worn.
    fn wear_preset(
        &mut self,
        rack: &mut Runtime,
        name: Option<String>,
        payload: nice_common::presets::Payload,
    ) {
        use nice_common::presets::Payload;
        // Whether the picture arrives in a tongue this rack can wear at
        // all: a slot saved by a parameter panel is not this rack's picture
        // wearing different clothes, and a name it carries is not this
        // rack's name either — a picture it cannot wear is worn as the
        // factory state, under the factory's own word.
        let readable = matches!(&payload, Payload::Text(_));
        let picture = match payload {
            Payload::Text(text) => {
                ron::from_str::<crate::RackPreferences>(&text).map_err(|e| e.to_string())
            }
            Payload::Values(values) if values.is_empty() => Ok(Default::default()),
            // A parameter snapshot is a picture in a tongue this rack does
            // not speak. Wearing the factory state is what the `Default`
            // row means wherever a panel meets a payload it cannot read.
            Payload::Values(_) => Ok(Default::default()),
        };
        let picture = match picture {
            Ok(picture) => picture,
            Err(error) => {
                rack.message = format!("Could not read that preset: {error}");
                return;
            }
        };
        // The name is chosen before the door, not after: the `Default` row
        // arrives nameless, and so does any picture in a tongue this rack
        // does not speak, and both leave wearing the module's word for the
        // factory state, the way every panel's does.
        let stored = name
            .clone()
            .filter(|_| readable)
            .unwrap_or_else(|| nice_common::presets::DEFAULT.to_owned());
        if !self.don(rack, Some(stored), &picture) {
            return;
        }
        self.history = Default::default();
        let news = match (&name, readable) {
            (Some(name), true) => format!("Loaded preset {name}"),
            // The name row reads `Default` by then, so what the news adds is
            // what that word turns out to mean here: a rack with nothing on
            // it and every trim at rest — whether the row said so or the
            // picture simply was not this rack's to wear.
            _ => "Loaded the default picture".to_owned(),
        };
        rack.message = news;
    }
    /// Put a read picture on the rack: the roster built through this window's
    /// loader, then [`Runtime::wear_picture`] — the rack taking its own roster,
    /// its values and the engine's slots — and finally this window repainting
    /// what it draws from what the rack took. What the caller does
    /// afterwards — clearing the undo stack for a load, keeping it for a
    /// walk onto the other side of a comparison, the news each of them says
    /// — is the caller's contract, not this one. `name` is what the chain
    /// will be called once it arrives: a load's own, or the name already
    /// worn when this is only the rack stepping between two pictures. A
    /// roster that cannot be built or wired leaves the rack untouched and
    /// says why.
    fn don(
        &mut self,
        rack: &mut Runtime,
        name: Option<String>,
        picture: &crate::RackPreferences,
    ) -> bool {
        let roster = match crate::runtime::roster(picture, &mut self.loader) {
            Ok(built) => built,
            Err(error) => {
                rack.message = error;
                return false;
            }
        };
        if !rack.wear_picture(name, roster, picture) {
            return false;
        }
        // Ids are never handed out twice, so the rack's own next number
        // must stand clear of everything the file named, too.
        self.next_id = self.next_id.max(
            picture
                .plugins
                .iter()
                .map(|saved| saved.id)
                .max()
                .unwrap_or(0)
                + 2,
        );
        self.refresh_mirrors(picture);
        true
    }
    /// Repaint the canvas' mirrors of a picture the rack has just worn on its
    /// own: the meters take the gains and breaks the file named, a bypassed
    /// card's stubs go quiet, a paused one's output meter starts its hold again.
    /// These are the drawing consequences of numbers the rack took without asking
    /// the window first — the facts themselves are the runtime's, and so is the
    /// engine's slot table they land on. Nothing is recorded: a load is a new
    /// beginning and a walk between two pictures is the operator's own history,
    /// and neither is a step to undo, which is what the setters used to be told
    /// by switching the recording off.
    fn refresh_mirrors(&mut self, picture: &crate::RackPreferences) {
        if let Some(wire) = self.wire_meters.get_mut(&(MASTER_WIRE_KEY, false)) {
            wire.gain_db = picture.output_gain_db;
            wire.set_latch_ceiling(picture.output_hot);
        }
        if let Some(wire) = self.wire_meters.get_mut(&(INPUT_JACK.0, true)) {
            wire.gain_db = picture.input_gain_db;
            wire.set_latch_ceiling(picture.input_hot);
        }
        self.gain_click = GainClick::default();
        self.meter_click = GainClick::default();
        for saved in &picture.plugins {
            for (side, (gain, open, hot)) in [
                (false, (saved.gain_in, saved.open_in, saved.hot_in)),
                (true, (saved.gain_out, saved.open_out, saved.hot_out)),
            ] {
                if let Some(wire) = self.wire_meters.get_mut(&(saved.id, side)) {
                    wire.gain_db = gain;
                    wire.open_circuit = open;
                    wire.set_latch_ceiling(hot);
                    if saved.bypassed {
                        wire.open = false;
                    }
                }
            }
            if saved.paused
                && !saved.bypassed
                && let Some(wire) = self.wire_meters.get_mut(&(saved.id, true))
            {
                wire.restart(now());
            }
            // A card a load replaced is not the card a drag or a typed number was
            // aimed at, however faithfully the pointer still rests where it was
            // drawn — the same cancellation `set_pause` and `set_bypass` make.
            if self.gain_drag.is_some_and(|(card, _, _)| card == saved.id) {
                self.gain_drag = None;
            }
            if self.gain_edit.is_some_and(|(card, _)| card == saved.id) {
                self.gain_edit = None;
                self.gain_input.set_focus(false);
            }
        }
    }
    /// The last thing the rack said about itself, if it has said anything:
    /// the runtime's message, which is the one place every door in this file
    /// and in the runtime writes its fact — a load refused, a chain stopping,
    /// a chain built, a preset kept. Each stage overwrites the last, so what
    /// stands is the last true statement rather than news going stale, and
    /// the caption and the canvas line read it from here rather than keeping
    /// a copy that could fall behind the rack it describes.
    ///
    /// Read at each mouth rather than once per frame: the frame is still
    /// writing messages by the time it draws, and the mouth that speaks last
    /// owes the listener the newest word.
    ///
    /// This is the rack's own word, not the canvas's: it reads the runtime and nothing
    /// else, which is why it is asked of the rack rather than of the frame that happens
    /// to be looking.
    fn said(rack: &Runtime) -> Option<&str> {
        (!rack.message.is_empty()).then_some(rack.message.as_str())
    }

    /// Which page a settings click opens.
    ///
    /// A rack that owns its audio opens the page it was asked for: the whole of it
    /// from the cog, one side of it from an endpoint card, because a capture device
    /// and a playback device are two questions and an operator may want to answer
    /// only the one in front of them.
    ///
    /// A rack standing inside a host has one page, and it is not about a device. The
    /// driver is whatever the host happens to be, the devices are the host's, the
    /// rate and the block are the host's — so every row of the machine's half would
    /// be a guess, sitting above a button that could open a stream nobody asked for.
    /// Every settings click therefore lands on the rack's own rows, which is no
    /// country at all: the two ends of a hosted rack's chain are chosen nowhere
    /// else, and the meter's colour is chosen here too.
    fn page_for(&self, half: PageScope) -> PageScope {
        if self.hosted {
            PageScope::Preferences
        } else {
            half
        }
    }
    /// Put a remembered document back on the rack: the same door a load
    /// walks — the roster and every value through the rack — without the load's
    /// aftermath. The undo stack is the operator's own work and a walk does not
    /// eat it, and the rack keeps wearing the name it wore, because an excursion
    /// is not a rename. A picture that will not build or wire says so, and the
    /// rack stays as it was.
    fn wear_document(&mut self, rack: &mut Runtime, text: String) {
        match ron::from_str::<crate::RackPreferences>(&text) {
            Ok(picture) => {
                let worn = rack.preset_name.clone();
                self.don(rack, worn, &picture);
            }
            Err(error) => {
                rack.message = format!("Could not read that picture: {error}");
            }
        }
    }
    /// The comparison's memory is the picture the rack gave up, and an
    /// edit is one of the two ways a rack gives one up: the first touch
    /// after a settle writes down the untouched document it is walking away
    /// from, before that touch lands. Later touches in the same excursion
    /// say nothing — the picture given up was the one the first touch left
    /// — and while a remembered picture is being worn an edit belongs to
    /// that picture, which the comparison keeps on its own side of the
    /// step. Every gesture door calls this before it writes; the replay
    /// flag answers for the doors a load or the history walks through.
    fn maybe_depart(&mut self, rack: &mut Runtime) {
        if self.replaying || self.compare.anchored() {
            return;
        }
        let abandoned = rack.document_text();
        self.compare.replaced(
            rack.preset_name.clone(),
            nice_common::presets::Payload::Text(abandoned),
        );
    }
    /// Run one step one way. Every value is written through the same setter the
    /// operator's own gesture used, for two reasons: a setter is the only place
    /// that knows all of a value's owners — the meter that draws it, the rack's
    /// record, the engine's slot table — and an undo that wrote only one of
    /// them would leave the rack drawing something the audio is not doing.
    ///
    /// Returns whether the rack took the step. Only a roster step can refuse;
    /// a trim or a switch always lands.
    fn replay(
        &mut self,
        rack: &mut Runtime,
        step: &crate::history::RackStep,
        direction: crate::history::Direction,
    ) -> bool {
        use crate::history::Direction;
        // Recording is off for the whole of this: see `record`.
        let was = std::mem::replace(&mut self.replaying, true);
        let taken = match step {
            crate::history::RackStep::Roster { before, after } => rack.edit(
                match direction {
                    Direction::Undo => before,
                    Direction::Redo => after,
                }
                .clone(),
            ),
            crate::history::RackStep::Trim {
                id, side, from, to, ..
            } => {
                self.set_trim(
                    rack,
                    *id,
                    *side,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
            crate::history::RackStep::Circuit {
                id, side, from, to, ..
            } => {
                self.set_open_circuit(
                    rack,
                    *id,
                    *side,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
            crate::history::RackStep::Polarity {
                id, side, from, to, ..
            } => {
                self.set_polarity(
                    rack,
                    *id,
                    *side,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
            crate::history::RackStep::MeterMode {
                id, side, from, to, ..
            } => {
                self.set_meter_mode(
                    rack,
                    *id,
                    *side,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
            crate::history::RackStep::Bypass { id, from, to, .. } => {
                self.set_bypass(
                    rack,
                    *id,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
            crate::history::RackStep::Pause { id, from, to, .. } => {
                self.set_pause(
                    rack,
                    *id,
                    match direction {
                        Direction::Undo => *from,
                        Direction::Redo => *to,
                    },
                );
                true
            }
        };
        self.replaying = was;
        taken
    }
    /// What one frost key code means to the shared chord machine.
    ///
    /// The rules of the chord — which press counts, that a key the window
    /// manager is repeating for a hand still holding it is not a second step,
    /// that shift turns the chord round — live in `nice_common::chord`, which
    /// every panel in this family reads the same way. What cannot be shared is
    /// the alphabet: the rack hears keys as winit codes and a plugin panel as
    /// keyboard-types codes, and those are two different enums even though both
    /// spell the keys the same. So each side writes its own few lines of
    /// translation, and this is the rack's.
    ///
    /// It is a function on its own because it wants testing without a window,
    /// and because it is the only place in the rack that knows a Mac command key
    /// answers for control. The rack never reads the event's modifier state:
    /// winit 0.30 does not report it on a key event at all, so the presses
    /// themselves are what arms the chord and `Mods::NONE` says so.
    fn chord_key(code: frost::KeyCode) -> nice_common::chord::ChordKey {
        use frost::KeyCode::{
            ControlLeft, ControlRight, KeyZ, ShiftLeft, ShiftRight, SuperLeft, SuperRight,
        };
        use nice_common::chord::ChordKey;
        match code {
            KeyZ => ChordKey::Z,
            ControlLeft | ControlRight | SuperLeft | SuperRight => ChordKey::Control,
            ShiftLeft | ShiftRight => ChordKey::Shift,
            _ => ChordKey::Other,
        }
    }
    /// Ctrl-Z takes the last thing back, Ctrl-Shift-Z puts it back. On macOS
    /// the command key answers for control, since that is where the operator's
    /// thumb already is and what every other Mac application says. The chord
    /// itself belongs to `nice_common::chord`, the same reader every plugin
    /// panel uses; this function only says what the rack's keys mean, and where
    /// the answer goes.
    ///
    /// The chord is read off the key events rather than off
    /// `Context::key_down`, because frost keeps the *level* of a key — put
    /// down on press, taken away on release — and a frame only samples it. A
    /// quick tap can have both its press and its release fall between two
    /// frames, and the frame that would have acted then asks and finds
    /// nothing held: the keystroke is gone, and nothing was ever late or
    /// busy about it. An event cannot be missed that way. The event is still
    /// handed back untouched, so every other key reader in the rack sees
    /// exactly the frost state it saw before.
    fn note_history_key(&mut self, key: &winit::event::KeyEvent) {
        // A preset list or name field owns the keyboard outright while it
        // stands: Ctrl-Z typed into a half-named preset is the field's own
        // editing chord, not the rack's — and the family rule says the
        // history keeps its hands off the keys that belong to a flow.
        if self.saver.active() {
            return;
        }
        let winit::keyboard::PhysicalKey::Code(code) = key.physical_key else {
            return;
        };
        let direction = self.history_chord.key(
            Self::chord_key(code),
            key.state == winit::event::ElementState::Pressed,
            key.repeat,
            nice_common::chord::Mods::NONE,
        );
        if let Some(direction) = direction {
            self.history_pending.note(direction);
        }
    }
    /// Run a step the operator asked for, by chord or by the button beside
    /// the settings cog.
    ///
    /// Left alone while the operator is doing something that owns the keyboard
    /// or the pointer: typing a number into a trim — where Ctrl-Z is the
    /// ordinary undo of a text field and must stay that way — the settings
    /// page, the plugin picker, and a card mid-drag, which is itself a roster
    /// edit in progress and would undo the wrong thing.
    fn apply_history(&mut self, rack: &mut Runtime, direction: crate::history::Direction) {
        if self.gain_input.focused()
            || self.settings_page
            || self.choosing.is_some()
            || self.drag.is_some()
            || self.mark_drag.is_some()
        {
            return;
        }
        self.gain_drag = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
        use crate::history::{Command, Direction};
        let empty = match direction {
            Direction::Undo => !self.history.can_undo(),
            Direction::Redo => !self.history.can_redo(),
        };
        if empty {
            // The rack says so instead of saying nothing, because the operator
            // pressed a key and is entitled to know whether it was heard.
            rack.message = match direction {
                Direction::Undo => "Nothing left to undo".into(),
                Direction::Redo => "Nothing to redo".into(),
            };
            return;
        }
        if rack.busy() {
            // The engine is still stopping, rebuilding or starting from the
            // last edit, and `Runtime::edit` would drop this one on the floor.
            // Saying so beats looking as though the keystroke was lost.
            rack.message = "The rack is still settling — try that again".into();
            return;
        }
        let step = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        };
        let Some(step) = step else {
            return;
        };
        let step = step.clone();
        let label = step.label();
        if !self.replay(rack, &step, direction) {
            // The rack said no and said why; the step stays where it was,
            // because nothing moved.
            return;
        }
        self.history.commit(direction);
        rack.message = format!("{} — {label}", direction.word());
    }
    /// Whether the switch on one wire stands open. The meter is asked rather
    /// than the record, because the meter is what the gap and the amber stub are
    /// drawn from: the two have to agree on the same frame, and a wire on the
    /// canvas has had its meter since the frame its card appeared.
    /// Whether a wire's switch stands open: the canvas' mirror where one
    /// has been born, and the rack's own record always behind it. A
    /// bypassed card's break is held, not laundered - the engine stays
    /// dry while the bypass lasts - but the gap, the stub and the
    /// toggle's own memory all read what the operator left, so a break
    /// made beside a bypassed card is seen, and the next right click
    /// closes it like any other.
    fn wire_open(&self, rack: &Runtime, id: u64, side: bool) -> bool {
        self.wire_meters
            .get(&(id, side))
            .map_or_else(|| rack.open_circuit(id, side), |wire| wire.open_circuit)
    }
    fn toggle_pause(&mut self, rack: &mut Runtime, id: u64) {
        let paused = !rack.paused(id);
        self.set_pause(rack, id, paused);
    }
    /// Pause or resume one card, and write the change to the history. The
    /// toggle is the operator's gesture and this is the act, which is what
    /// lets an undo arrive at the same place a click does: pausing the card
    /// that is already paused is not a thing that happened, and both paths
    /// know that here rather than in two places.
    fn set_pause(&mut self, rack: &mut Runtime, id: u64, paused: bool) {
        self.maybe_depart(rack);
        self.gain_click = GainClick::default();
        self.meter_click = GainClick::default();
        let was = rack.paused(id);
        rack.set_paused(id, paused);
        if self.gain_drag.is_some_and(|(card, _, _)| card == id) {
            self.gain_drag = None;
        }
        if self.gain_edit.is_some_and(|(card, _)| card == id) {
            self.gain_edit = None;
            self.gain_input.set_focus(false);
        }
        if paused
            && !rack.bypassed(id)
            && let Some(meter) = self.wire_meters.get_mut(&(id, true))
        {
            meter.restart(now());
        }
        rack.message = if paused {
            if rack.bypassed(id) {
                "Plugin paused; dry bypass remains active"
            } else {
                "Plugin paused: output muted"
            }
        } else {
            "Plugin resumed"
        }
        .into();
        let step = crate::history::RackStep::Pause {
            name: self.owner_name(rack, id),
            id,
            from: was,
            to: paused,
        };
        self.record(step);
    }
    fn toggle_bypass(&mut self, rack: &mut Runtime, id: u64) {
        let bypassed = !rack.bypassed(id);
        self.set_bypass(rack, id, bypassed);
    }
    /// Bypass or restore one card, and write the change to the history. See
    /// `set_pause` for why the toggle and the act are two functions.
    fn set_bypass(&mut self, rack: &mut Runtime, id: u64, bypassed: bool) {
        self.maybe_depart(rack);
        self.gain_click = GainClick::default();
        self.meter_click = GainClick::default();
        let was = rack.bypassed(id);
        rack.set_bypassed(id, bypassed);
        if bypassed {
            for side in [false, true] {
                if let Some(meter) = self.wire_meters.get_mut(&(id, side)) {
                    meter.open = false;
                }
            }
            if self.gain_drag.is_some_and(|(card, _, _)| card == id) {
                self.gain_drag = None;
            }
            if self.gain_edit.is_some_and(|(card, _)| card == id) {
                self.gain_edit = None;
                self.gain_input.set_focus(false);
            }
        }
        rack.message = if bypassed {
            "Card bypassed: unity dry signal"
        } else {
            "Card enabled"
        }
        .into();
        let step = crate::history::RackStep::Bypass {
            name: self.owner_name(rack, id),
            id,
            from: was,
            to: bypassed,
        };
        self.record(step);
    }
    /// A right-click on cable outside the meter flips one wire and updates the rack's
    /// message line. Every way of pointing at a wire ends here — the long
    /// connector between two meters, a card's own short run, the head feed from
    /// `IN`, the run into `OUT`, the stub box — so they cannot answer with
    /// different words, or worse, different states.
    fn toggle_wire(&mut self, rack: &mut Runtime, id: u64, side: bool) {
        let open = !self.wire_open(rack, id, side);
        self.set_open_circuit(rack, id, side, open);
        // The master's run into `OUT` names itself: no card stands behind
        // it, and the words say what falls silent.
        if id == MASTER_WIRE_KEY {
            rack.message = if open {
                "Output wire is open — the rack falls silent".into()
            } else {
                "Output wire is closed again — sound reaches the jack".into()
            };
            return;
        }
        // Named by the card it hangs on, since that is what an operator is
        // looking at when they reach for a wire. A card that has just been
        // removed leaves the line alone: there is nothing left to point at.
        let Some(card) = rack.cards.iter().find(|card| card.id.0 == id) else {
            return;
        };
        let name = short(&card.name, 20);
        let side = if side { "output" } else { "input" };
        rack.message = if open {
            format!("{name} {side} wire is open — nothing passes it")
        } else {
            format!("{name} {side} wire is closed again")
        };
    }
    /// Invert or calm one meter's terminal, and write the change to the
    /// history. The mirror needs nothing here: the rack is the polarity's
    /// only truth, and every reader draws it from [`Runtime::inverted`] at
    /// the frame it paints — a stub that has never had a meter behind it
    /// still says inverted, which no per-meter copy could promise.
    fn set_polarity(&mut self, rack: &mut Runtime, id: u64, side: bool, inverted: bool) {
        self.maybe_depart(rack);
        let from = rack.inverted(id, side);
        rack.set_polarity(id, side, inverted);
        let step = crate::history::RackStep::Polarity {
            name: self.owner_name(rack, id),
            id,
            side,
            from,
            to: inverted,
        };
        self.record(step);
    }
    /// The middle button on a meter face: the phase operation flips, and
    /// the status line says which terminal it just happened to, because a
    /// sign that changes in silence is the one mistake an operator should
    /// never have to hunt for.
    fn toggle_polarity(&mut self, rack: &mut Runtime, id: u64, side: bool) {
        let inverted = !rack.inverted(id, side);
        self.set_polarity(rack, id, side, inverted);
        let owner = self.owner_name(rack, id);
        let what = if id == MASTER_WIRE_KEY {
            "Output wire".into()
        } else if id == INPUT_JACK.0 {
            "Input wire".into()
        } else {
            format!("{owner} {}", if side { "output" } else { "input" })
        };
        rack.message = if inverted {
            format!("{what} meter inverted — it now passes minus itself")
        } else {
            format!("{what} meter passes on as written again")
        };
    }
    /// Run one meter hot, or put it back to reading plain, and write the
    /// change to history. The rack holds the mode; this is where the GUI's
    /// peak-hold moves its law to match: the lanes' latch line goes to the
    /// overshoot ceiling or back to full scale while the readings themselves
    /// stand. Content a hot meter let pass becomes a report again under the
    /// strict line — the next tick re-latches it, honestly — and a report a
    /// plain meter was holding stays held until somebody clicks it away,
    /// whatever line the meter now reads by.
    fn set_meter_mode(&mut self, rack: &mut Runtime, id: u64, side: bool, hot: bool) {
        self.maybe_depart(rack);
        let from = rack.hot(id, side);
        rack.set_hot_mode(id, side, hot);
        if let Some(meter) = self.wire_meters.get_mut(&(id, side)) {
            meter.set_latch_ceiling(hot);
        }
        let step = crate::history::RackStep::MeterMode {
            name: self.owner_name(rack, id),
            id,
            side,
            from,
            to: hot,
        };
        self.record(step);
    }
    /// The double button on a meter face: the reading mode flips, and the
    /// status line says which terminal it just happened to and what it now
    /// reads past — the same voice the phase's middle button speaks in,
    /// because a meter that changes its own law in silence is a meter an
    /// operator cannot trust a number from.
    fn toggle_meter_mode(&mut self, rack: &mut Runtime, id: u64, side: bool) {
        let hot = !rack.hot(id, side);
        self.set_meter_mode(rack, id, side, hot);
        let owner = self.owner_name(rack, id);
        let what = if id == MASTER_WIRE_KEY {
            "Output wire".into()
        } else if id == INPUT_JACK.0 {
            "Input wire".into()
        } else {
            format!("{owner} {}", if side { "output" } else { "input" })
        };
        rack.message = if hot {
            format!("{what} meter runs hot — reading to +{HOT_DB:.0} dB, held red only past it")
        } else {
            format!("{what} meter reads plain again — over full scale is held until clicked")
        };
    }
    /// Acknowledge a clip: the meter clicked goes back to its resting colour
    /// and so does every meter downstream of it, which is the rule for a rack
    /// rather than for a meter — a clip three stages upstream has already been
    /// measured again by everything after it, and clearing one of them by hand
    /// while the rest stay red would describe a signal that no longer exists.
    ///
    /// The click is the read, wherever it lands and whether or not the meter
    /// clicked is itself red. An older law required the clicked meter to be
    /// red — a guard against wiping unread reports when a meter was merely
    /// opened — but it made the rack unusable in its most ordinary weather:
    /// once the head of a hot stretch had cleared, every click there was a
    /// silent no-op, and the reds further along could not be reached from
    /// anywhere the operator's hand naturally went. A deliberate click at a
    /// point on the chain now says *this report is retired from here on*;
    /// what it cannot retire is the signal — a clip that is still live
    /// re-latches every meter the click cleared, immediately and honestly.
    fn acknowledge_clip(&mut self, rack: &mut Runtime, clicked: MeterPos) {
        let covered = acknowledged(clicked, &groups(&rack.cards));
        for pos in covered {
            match pos {
                MeterPos::MasterIn => self.input.clear_clip(),
                MeterPos::MasterOut => self.output.clear_clip(),
                MeterPos::Wire(id, side) => {
                    if let Some(wire) = self.wire_meters.get_mut(&(id, side)) {
                        wire.clear_clip();
                    }
                }
            }
        }
    }

    /// How many channels a wire carries, as the GUI draws them: the
    /// card's own count on the stub's side — inputs for the lead into a
    /// card, outputs for the lead out of it — clamped to the two lanes
    /// the rack draws and the engine's metering folds into. The rack's own
    /// output jack is the route's far end, and anything the rack has no
    /// card for — a meter outliving its card — reads as whichever end that
    /// stub hangs off, which only ever keeps a gone meter's last lanes
    /// decaying in the right shape.
    fn wire_lanes(&self, rack: &Runtime, id: u64, side: bool) -> usize {
        let route = rack.route();
        if id == MASTER_WIRE_KEY {
            return route.output.count().clamp(1, 2);
        }
        // The `IN` jack carries the capture itself: however many channels
        // the device delivers, and no card arithmetic in between.
        if id == INPUT_JACK.0 {
            return route.input.count().clamp(1, 2);
        }
        rack.cards.iter().find(|card| card.id.0 == id).map_or_else(
            || {
                if side { route.output } else { route.input }
                    .count()
                    .clamp(1, 2)
            },
            |card| {
                if side { card.outputs } else { card.inputs }
                    .count()
                    .clamp(1, 2)
            },
        )
    }
    /// The corner readout and the vertical meter of one wire slot, drawn at
    /// pre-computed geometry: `track` is the meter column's centre and
    /// `corner` the dB readout's centre. A card's pair hangs off its face;
    /// the master output's pair hangs off the rack's `OUT` jack, where the
    /// same gestures trim the summed signal and `paused` never holds.
    #[allow(clippy::too_many_arguments)]
    fn paint_wire_meter(
        &mut self,
        rack: &mut Runtime,
        ctx: &mut Context,
        dt: f32,
        mouse: Option<[f32; 2]>,
        down: bool,
        clicked: bool,
        gain_reset: Option<(u64, bool)>,
        // The face whose double-click this frame answers, if any: the
        // meter that switches reading mode instead of running its click's
        // ordinary gesture. See the press block where it is computed.
        mode_toggle: Option<(u64, bool)>,
        id: u64,
        side: bool,
        track: [f32; 2],
        corner: [f32; 2],
        paused: bool,
        band: Band,
    ) {
        let [gx, gy] = corner;
        // The readout stands on every card the rack draws and is
        // drawn by the rack alone: entry or not, expanded or
        // collapsed, and whatever plugin the card happens to hold.
        // So every fact the rest of this body needs is copied out
        // once, here — the editor below writes through `&mut self`,
        // and a card whose stub was never clicked has no meter to
        // borrow at all, only the gain the engine is already
        // applying, which is the same number.
        let wire = self.wire_meters.get(&(id, side));
        let key = wire_slot_key(id, side);
        let (gain_db, clip) = corner_reading(wire, key.and_then(|key| rack.wires.gain_of(key)));
        // What the meter has to report: its latch, a clip at full scale on a
        // plain meter and a crest past its ceiling on a hot one. This is the
        // one thing that colours the ground the track stands on. A hot meter
        // climbing through full scale reads a drive the trim beside it was set
        // to ask for, so the column keeps the ground it has at rest; the wider
        // `clip` below is [`WireMeter::wears_red`], which the stub and the
        // corner digits still brighten with on the way past.
        let report = wire.is_some_and(WireMeter::clipping);
        // The terminal's phase, read from the rack like every other wire
        // fact: it is what makes the corner print its `Ø`, and the editor
        // below still adopts the bare number — a phase is not arithmetic
        // an operator types.
        let inverted = rack.inverted(id, side);
        // The terminal's reading mode, from the rack like every other wire
        // fact: it is what folds the track's scale and reddens the marks
        // above full scale, and — like the phase — what a
        // stub that has never had a meter behind it still says, which no
        // per-meter copy could promise.
        let hot = rack.hot(id, side);
        let open = wire.is_some_and(|meter| meter.open);
        // MIDI lights a stub wherever its bytes actually passed: the engine
        // stamps each card on arrival and on emission, and the two jacks
        // report the rack's own ingress. An open stub draws the bar too —
        // the byte rode the terminal even if the cable behind it is cut —
        // and no reading mode excuses a terminal from telling the truth.
        let midi_ms = rack.node_midi_ms(id);
        // The bar stands just above whatever the terminal actually shows:
        // the full track's crown when the meter is open, the stub box's
        // when folded. One bar per terminal, never a second copy.
        let midi_recent = nice_common::timing::now_ms().saturating_sub(midi_ms) <= 200;
        if midi_recent
            && let Some((my, mhalf)) = if open {
                band.rect(track[1], TRACK_HALF)
            } else {
                band.rect(track[1], STUB_TALL)
            }
        {
            ctx.rectangle(
                track[0],
                my - mhalf - 4.0,
                STUB_HALF,
                1.5,
                nice_common::style::GREEN,
                0.40,
            );
        }
        // Only an open meter draws a track, and an open meter always
        // has an entry, so the defaults below are never read; −120 dB is
        // what `db` calls silence anyway. The track draws its lanes
        // separately — a stereo wire shows one bar and one peak line per
        // channel, the way its wiring draws two lines — so what is
        // carried down is the pair of lane readings, not one folded
        // number.
        let lanes = self.wire_lanes(rack, id, side);
        let lane_readings: [(f32, f32, bool); 2] =
            wire.map_or([(-120.0, -120.0, false); 2], |meter| {
                std::array::from_fn(|lane: usize| {
                    (
                        meter.peaks[lane].level_db(),
                        meter.peaks[lane].peak_db(),
                        meter.peaks[lane].clipping(),
                    )
                })
            });
        let dragging = self
            .gain_drag
            .is_some_and(|(drag_id, grabbed, _)| drag_id == id && grabbed == side);
        if !paused {
            // The corner readout is the numeric handle: a click
            // adopts the trim's value into the field and the number
            // becomes editable in place. `clicked` is already false
            // while an editor stands, so one click opens exactly one
            // field, and the same press that opened it lands on the
            // field's own mouse handling below.
            if clicked
                && gain_reset != Some((id, side))
                && band.sees(gy, GAIN_HALF_H + 1.0)
                && self.choosing.is_none()
                && self.gain_drag.is_none()
                && hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
            {
                self.gain_edit = Some((id, side));
                self.gain_input.adopt(format!("{:+.1}", gain_db));
                self.gain_input.set_focus(true);
            }
            let editing = self.gain_edit == Some((id, side));
            // What the corner prints, and with it whether the corner
            // stands at all: the trim to one decimal, blank at unity
            // — except while this wire's drag holds the pointer, when
            // the corner is that drag's live readout and prints
            // through zero until the release answers a quiet wire.
            let label = corner_label(gain_db, inverted, dragging);
            // The box is the number's frame, so it goes with the
            // number, and it stays for the editor whose field stands
            // inside it. Only the drawn corner ever goes away: the
            // rect is still the click and double-click target at
            // unity, so the wire's gain stays reachable at exactly
            // the pixels it always stood on. The mode adds no box:
            // the frame it wears rides whatever box the number drew,
            // so a hot meter is outlined only where a plain one would
            // have shown a box at all — never at unity, where there is
            // no number to frame.
            if (editing || label.is_some())
                && let Some((by, bhalf)) = band.rect(gy, GAIN_HALF_H)
            {
                ctx.rectangle(
                    gx,
                    by,
                    GAIN_HALF_W,
                    bhalf,
                    style::BACKDROP,
                    if editing { 0.35 } else { 0.3 },
                );
                if hot {
                    hot_outline(ctx, gx, by, GAIN_HALF_W, bhalf);
                }
            }
            // The gain in dB to one decimal, centred in that box —
            // the clickable numeric handle, no unit suffix. Above
            // full scale it turns red with the rest of the meter:
            // the readout is the part of the meter you are most
            // likely to be looking at, and a clip that only shows up
            // in the track is a clip you will miss.
            if !editing
                && band.sees(gy, GAIN_HALF_H + 1.0)
                && let Some(label) = label
            {
                banded(ctx, band, |ctx| {
                    ctx.text(
                        gx,
                        gy,
                        &self.font,
                        label,
                        GAIN_TEXT,
                        500.0,
                        if clip {
                            nice_common::knob::RED
                        } else {
                            style::TEXT
                        },
                        0.3,
                    );
                });
            }
            // The field, drawn exactly where the readout stands.
            // frost's `TextInput` owns the editing — keys, caret,
            // selection, blink — and these calls draw its state at
            // the box's own anchors: the value's visible block is
            // centred on `gx` and the caret and selection columns
            // share that origin, so view and editor are the same
            // pixels. frost anchors its popup-sized field's text to
            // its left padding instead; the rack's 24 px box
            // centres, on purpose. A draft wider than the rect
            // spills past it, as frost's own field does; a dB value
            // never needs one.
            if editing {
                banded(ctx, band, |ctx| {
                    let left = gx - GAIN_HALF_W;
                    let bottom = gy - GAIN_HALF_H;
                    let right = gx + GAIN_HALF_W;
                    let top = gy + GAIN_HALF_H;
                    let accent = style::GREEN;
                    let committed = self.gain_input.process_keys(ctx, dt);
                    self.gain_input
                        .process_mouse(mouse, down, [left, bottom, right, top]);
                    let draft = self.gain_input.buffer().to_string();
                    let chars: Vec<char> = draft.chars().collect();
                    let scroll = self.gain_input.scroll_offset();
                    let shown = chars.len().min(scroll + GAIN_COLS);
                    // The visible block's columns, measured from the
                    // block's centred left edge — the anchor the static
                    // readout draws its string around.
                    let half = (shown - scroll) as f32 * GAIN_CHAR_W / 2.0;
                    let col_x = |col: usize| gx - half + (col - scroll) as f32 * GAIN_CHAR_W;
                    if let Some((start, end)) = self.gain_input.selection_range() {
                        let a = start.max(scroll);
                        let b = end.min(scroll + GAIN_COLS).min(chars.len());
                        if a < b {
                            let x0 = col_x(a);
                            let x1 = col_x(b);
                            ctx.rectangle(
                                (x0 + x1) / 2.0,
                                gy,
                                (x1 - x0) / 2.0,
                                GAIN_HALF_H,
                                Color { a: 0.30, ..accent },
                                0.35,
                            );
                        }
                    }
                    if shown > scroll {
                        let visible: String = chars[scroll..shown].iter().collect();
                        ctx.text(
                            gx,
                            gy,
                            &self.font,
                            visible,
                            GAIN_TEXT,
                            500.0,
                            style::TEXT,
                            0.35,
                        );
                    }
                    if self.gain_input.focused() {
                        if self.gain_input.blink_on() {
                            let cx = col_x(self.gain_input.cursor_column());
                            ctx.line(cx, bottom + 5.0, cx, top - 5.0, accent, 1.5, 0.35);
                        }
                        for [x0, y0, x1, y1] in [
                            [left, bottom, right, bottom],
                            [left, top, right, top],
                            [left, bottom, left, top],
                            [right, bottom, right, top],
                        ] {
                            ctx.line(x0, y0, x1, y1, accent, 2.0, 0.35);
                        }
                    }
                    if committed {
                        // Enter answers the editor: a number is written
                        // back and the field closes; a draft that is not
                        // one keeps the field open and says what it
                        // wanted.
                        match parse_gain(&draft) {
                            Some(db) => {
                                self.set_trim(rack, id, side, db);
                                self.gain_edit = None;
                                self.gain_input.set_focus(false);
                            }
                            None => rack.message = "Type a dB number".to_string(),
                        }
                    }
                });
            }
        }
        // Everything the corner needed is drawn; the rest of this
        // body is the meter proper, which only an open box has.
        if !open {
            // Collapsed: the stub box on the wire is all of the meter
            // that draws, and the trim readout above it stands or
            // blanks on its own rule.
            // The peak-hold keeps ticking in the loop over
            // `wire_meters`, so re-opening finds the meter where it
            // was left.
            return;
        }
        if clicked
            && mode_toggle != Some((id, side))
            && !paused
            && self.choosing.is_none()
            && self.gain_drag.is_none()
            && self.gain_edit.is_none()
            && let Some([_, my]) = mouse
            && hit(mouse, track[0], track[1], 4.5, TRACK_HALF)
            && !hit(mouse, track[0], track[1], STUB_HALF, STUB_TALL)
        {
            // Grabbing the track turns the meter into the gain
            // slider: the grab records the pointer height so the
            // drag is relative from here. The stub box sits at
            // the track centre and keeps its toggle, so it is
            // excluded from the grab. A press the frame's
            // double-click block has claimed for the mode switch
            // grabs nothing — the veto above gives the second
            // click of a pair to the mode, not to the slider.
            self.gain_drag = Some((id, side, my));
            // The track is the other half of the meter body, so it
            // acknowledges a clip just as the stub does — pulling the
            // gain down and clearing the report are the same gesture
            // on the same thing. The dB readout in the card corner is
            // deliberately not: it is where the operator goes to look
            // at the trim, and the clip should still be there when
            // they arrive.
            self.acknowledge_clip(rack, MeterPos::Wire(id, side));
        }
        let hovered = dragging || hit(mouse, track[0], track[1], 4.5, TRACK_HALF);
        // The vertical meter carries the card's full height, screen y
        // pointing up. A plain meter scales over the last 48 dB; a hot
        // one keeps the same column and folds it at full scale — −48…0 in
        // the bottom half, 0…+24 in the top — so the new full scale stands
        // on the centre line. The mode is
        // all scale and mark, never geometry: the rack's heights are
        // mode-independent to the pixel. The track brightens while
        // grabbed or hovered, saying "this is the slider" before the
        // first drag even starts.
        //
        // A wire wider than mono draws its lanes as parallel columns
        // close together, centred on the same line the wiring puts its
        // parallel strokes on: the background and the scale marks stay
        // one object — the report and the hover colour the whole meter,
        // and the operator acknowledges the wire, not a channel of it —
        // while the level bars and the peak lines belong to a lane.
        // Mono keeps the exact column it always drew; stereo just
        // splits it.
        let lane_half = if lanes > 1 { 1.2 } else { 3.0 };
        let bg_half = if lanes > 1 { 2.75 } else { 3.0 };
        // The meter's column answers the band: the bar is cut where the
        // glass cuts it, and every mark, lane and line on it stands only
        // where it itself still fits. A meter scrolled wholly past the
        // edge is simply not there.
        if let Some((by, bhalf)) = band.rect(track[1], TRACK_HALF) {
            ctx.rectangle(
                track[0],
                by,
                bg_half,
                bhalf,
                if report {
                    if hovered {
                        style::CLIP_TRACK_HOVER
                    } else {
                        style::CLIP_TRACK
                    }
                } else if hovered {
                    style::PLOT_HOVER
                } else {
                    style::PLOT
                },
                0.3,
            );
            let lane_x = |lane: usize| track[0] + lane_offset(lane, lanes);
            for (lane, &(lane_level, _, lane_clip)) in lane_readings.iter().enumerate().take(lanes)
            {
                let t = meter_pos(lane_level, hot);
                // The bar is the level, in both modes. A hot meter reads on past
                // full scale, so the part of its bar above the 0 dBFS line is
                // drawn red where a plain meter's column simply stops: that
                // split is the mode's *reading*, as live as the level it follows,
                // so it walks back under the line and turns green with the drive.
                // A report is the other red, and the one that stays: the meter's
                // own latch — at +24 dBFS in this mode — reddens the bar whole,
                // from its bottom edge up, and holds it for a click. A plain
                // meter has no line to split on, its full scale being the
                // column's top edge, so it keeps the one colour and the law
                // `lane_red` states.
                let split = if lane_clip { None } else { bar_split(hot) };
                if let Some(split) = split {
                    let under = t.min(split);
                    if under > 0.0
                        && let Some((gy, ghalf)) =
                            band.rect(track[1] - 56.0 + 56.0 * under, 56.0 * under)
                    {
                        ctx.rectangle(lane_x(lane), gy, lane_half, ghalf, LEVEL, 0.3);
                    }
                    if t > split
                        && let Some((ry, rhalf)) =
                            band.rect(track[1] - 56.0 + 56.0 * (split + t), 56.0 * (t - split))
                    {
                        ctx.rectangle(
                            lane_x(lane),
                            ry,
                            lane_half,
                            rhalf,
                            nice_common::knob::RED,
                            0.3,
                        );
                    }
                } else if t > 0.0
                    && let Some((ly, lhalf)) = band.rect(track[1] - 56.0 + 56.0 * t, 56.0 * t)
                {
                    ctx.rectangle(
                        lane_x(lane),
                        ly,
                        lane_half,
                        lhalf,
                        if lane_red(lane_clip, lane_level) {
                            nice_common::knob::RED
                        } else {
                            LEVEL
                        },
                        0.3,
                    );
                }
            }
            // Scale marks every 6 dB, at the plain column's own width and
            // thickness — the mode never widens or thickens a division, not
            // even its own — mapped through the meter's scale so a plain track
            // lands exactly where it always did: one every 14 px, the −48
            // floor and 0 ceiling left to their own edges. A hot track runs
            // the sixes on past full scale to below its ceiling, 14 px apart
            // there, the overshoot half earning plain's spacing, while the
            // sub-full-scale half doubles up at seven px where the column's
            // extra half lives. Only the marks above full scale are red, and
            // `mark_color` owns that law: full scale itself is marked like any
            // other six, in the ordinary colour, standing at the column's
            // middle where the stub hangs.
            for step in 1..if hot { 12 } else { 8 } {
                let db = -48.0 + step as f32 * 6.0;
                if let Some((my, mhalf)) =
                    band.rect(track[1] - 56.0 + 112.0 * meter_pos(db, hot), TICK_HALF_H)
                {
                    ctx.rectangle(track[0], my, bg_half, mhalf, mark_color(hot, db, clip), 0.3);
                }
            }
            // Full scale's own mark, on a hot meter: the stub box's own flanks
            // in red. The box is wider than the column, so a strip of it shows
            // on each side; these bars are exactly those strips — the same
            // offset from the column, the same width, the same height — laid
            // over whatever colour the box was carrying.
            if hot && let Some((my, mhalf)) = band.rect(track[1], STUB_TALL) {
                let flank = (STUB_HALF + bg_half) / 2.0;
                let strip = (STUB_HALF - bg_half) / 2.0;
                for side in [-1.0, 1.0] {
                    ctx.rectangle(
                        track[0] + side * flank,
                        my,
                        strip,
                        mhalf,
                        nice_common::knob::RED,
                        0.4,
                    );
                }
            }
            for (lane, &(_, lane_peak, lane_clip)) in lane_readings.iter().enumerate().take(lanes) {
                let p = meter_pos(lane_peak, hot);
                // Dimmed to slate so the white gain line stays the one
                // bright mark on the track, and red where `lane_red` says: a
                // marker standing above full scale — on a hot meter, one out on
                // the overshoot half — and any marker a report is holding. A
                // stereo meter puts one peak line on each lane; the trim rides
                // the wire, so its white line below spans both.
                if let Some((py, phalf)) = band.rect(track[1] - 56.0 + 112.0 * p, 1.0) {
                    ctx.rectangle(
                        lane_x(lane),
                        py,
                        if lanes > 1 { 1.45 } else { 4.5 },
                        phalf,
                        if lane_red(lane_clip, lane_peak) {
                            nice_common::knob::RED
                        } else {
                            style::PEAK_HOLD
                        },
                        0.3,
                    );
                }
            }
            if !paused && let Some((ty, thalf)) = band.rect(gain_line_y(gain_db, track[1]), 0.5) {
                ctx.rectangle(track[0], ty, 4.5, thalf, style::TRIM_LINE, 0.3);
            }
        }
    }
}
/// The rows a rack puts below the shared audio block: the settings of its own
/// document, in the order the operator meets them.
///
/// The gate is on every page. It is the rack's picture rather than its wiring — a
/// meter stub's colour threshold — so a rack with a device and a rack inside a host
/// both own the choice, and the row has been here since the page did.
///
/// The two widths are on a hosted page only, and that is not a shortcut: they are
/// the two ends of the chain, and where a rack gets its ends from depends on who
/// opened the stream. [`crate::runtime::Route::of_hosted`] reads these two fields,
/// which makes them the hosted rack's choice to make — a rack inside a host has no
/// device to answer for either end, and today has no way to say otherwise except by
/// editing its file. A rack that opened devices has them answered twice over: one
/// capture channel is a fact about a capture device, and the playback width is how
/// many channels the chosen route carries. Offering those rows to such a rack would
/// be offering the machine its own answers back, with a chain rebuild behind them.
fn extra_rows(rack: &Runtime, hosted: bool) -> Vec<nice_common::ui::ExtraRow> {
    // The gate's options are labelled with the numbers they stand for, because
    // the page titles the default row with the raw it is the default for — a unit
    // written into an option would be painted over on that one row. The unit
    // belongs to the label instead.
    let gate = rack.meter_gate();
    let mut rows = vec![nice_common::ui::ExtraRow {
        label: "Meter gate (dB)".into(),
        options: crate::METER_GATES
            .iter()
            .map(|db| {
                let text = crate::meter_gate_text(*db);
                (text.clone(), text)
            })
            .collect(),
        default: crate::meter_gate_text(crate::METER_GATE_DEFAULT_DB),
        current: (gate != crate::METER_GATE_DEFAULT_DB).then(|| crate::meter_gate_text(gate)),
    }];
    if hosted {
        let ends = &rack.applied.preferences;
        rows.push(width_row("Capture width", ends.input_width));
        rows.push(width_row("Playback width", ends.output_width));
    }
    rows
}

/// One end of the rack, as a row: the width it is wired at now, or the row's own
/// default when the document never chose one.
///
/// The default entry is the unspoken state rather than a width, which is how a rack
/// picked up before this choice existed, or one whose operator never touched the
/// row, keeps the ends it has always been wired for — and picking `Default` back
/// again un-says the choice instead of pinning mono and stereo down as values the
/// file has to carry.
fn width_row(label: &str, width: Option<crate::Width>) -> nice_common::ui::ExtraRow {
    nice_common::ui::ExtraRow {
        label: label.into(),
        options: ["Default", "Mono", "Stereo"]
            .iter()
            .map(|word| (word.to_string(), word.to_string()))
            .collect(),
        default: "Default".into(),
        current: width.map(|width| crate::width_text(width).to_string()),
    }
}

impl Process for RackUi {
    fn render_when_occluded(&self) -> bool {
        // A hidden canvas normally rests: frost drops its redraws while the
        // window is occluded, and the loop sleeps until something wakes it.
        // On Windows that sleep would now take the hosted editors' only
        // clock with it — their frames are separate top-level windows that
        // can sit fully visible on another monitor while this canvas hides
        // behind a browser, and every one of them paints from the poke at
        // the end of a drawn frame (see `editors::Windows::poke`). So while
        // an editor is open the beat outlives the canvas: occluded frames
        // keep drawing, and the blocking present keeps them on the
        // retrace's tempo rather than a spun core. Close the last editor
        // and the canvas earns its rest back; off Windows every panel kept
        // its own clock and a hidden canvas was always free to sleep.
        cfg!(windows) && self.windows.editors_open()
    }
    fn native_about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        self.ui_load.poll();
        // The rack's own business — the card editors' messages, the byte-states the
        // operator is changing in them, the chain this rack is being asked to build —
        // runs on the beat before the loop sleeps, which is where it has always run:
        // outside the frame frost times, so none of it is charged to a drawing.
        self.on_beat(|ui, rack| {
            let t_service = host_profile::millis();
            ui.windows.service(event_loop, rack);
            let t_capture = host_profile::millis();
            ui.windows.capture(rack);
            let t_tick = host_profile::millis();
            rack.tick();
            let t_end = host_profile::millis();
            if let Some(profile) = ui.host_profile.as_mut() {
                profile.note(host_profile::SERVICE, t_capture - t_service, t_end);
                profile.note(host_profile::CAPTURE, t_tick - t_capture, t_end);
                profile.note(host_profile::TICK, t_end - t_tick, t_end);
            }
            if rack.closing && rack.stopped() {
                event_loop.exit();
            }
        });
    }
    fn native_window_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        id: winit::window::WindowId,
        event: &winit::event::WindowEvent,
    ) -> bool {
        if self.ui_window == Some(id)
            && let winit::event::WindowEvent::Occluded(occluded) = event
        {
            self.ui_occluded = *occluded;
            self.ui_load.rendering(!*occluded);
        }
        let t_event = host_profile::millis();
        // A card editor's message names the card, and answering it means reading and
        // writing that plugin through the rack. A beat that cannot have the rack
        // answers nothing: the message stays where the window manager keeps it, and
        // the next one arrives with a beat of its own.
        let handled = self
            .on_beat(|ui, rack| ui.windows.event(id, event, rack))
            .unwrap_or(false);
        if let Some(profile) = self.host_profile.as_mut() {
            profile.note(
                host_profile::EVENT,
                host_profile::millis() - t_event,
                host_profile::millis(),
            );
        }
        if handled {
            return true;
        }
        // The rack's own shortcuts, read here rather than in the frame: see
        // `note_history_key`. Everything is handed back — this never returns
        // true — so frost still tracks every key exactly as it did.
        if let winit::event::WindowEvent::KeyboardInput { event: key, .. } = event {
            self.note_history_key(key);
        }
        if matches!(event, winit::event::WindowEvent::CloseRequested) {
            // Shutdown must also complete while hidden, without a draw frame.
            self.on_beat(|_, rack| rack.close());
            return true;
        }
        if matches!(event, winit::event::WindowEvent::Focused(false)) {
            // A window that goes away does not say which keys it was holding.
            // Forgetting them is what keeps a Ctrl pressed before an
            // alt-tab from turning the next lone Z into an undo.
            self.history_chord.forget();
        }
        false
    }

    fn file_wanted(&self, path: &Path) -> bool {
        // Asked before a drag is allowed to become a drop, by a host window that
        // owns the panel — which is the only way an inner rack can be told a file
        // is coming at all. Answering here is the rack saying it can load this
        // file; the alternative is a promise the shell shows the operator and the
        // rack then breaks.
        is_clap(path)
    }
    fn file_hovered(&mut self, path: Option<PathBuf>) {
        self.external_drag = path.is_some();
    }
    fn file_dropped(&mut self, path: PathBuf) {
        // A landed file ends the drag as far as this application is concerned,
        // so end the hover here too instead of waiting for the compositor's
        // `leave`. The target region is drawn from `external_drag` alone, so a
        // drag session that stopped talking mid-flight would otherwise leave a
        // bar following the real cursor until the next drag replaced it. The
        // landing point is unaffected: an uncaptured drop keeps querying the
        // live cursor wherever this flag stands.
        self.external_drag = false;
        if self.drops.len() < 16 {
            self.drops.push_back(Dropped {
                path,
                point: None,
                captured: false,
            });
        } else {
            // The refusal is the rack's sentence to say, so it waits for the rack;
            // the files themselves are already queued and will be read by whichever
            // frame next has the rack to walk.
            self.on_beat(|_, rack| {
                rack.message = "Too many queued files; drop them in smaller groups".into();
            });
        }
    }
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        // A frame is drawn with the rack or not at all. Everything a frame draws reads
        // cards, wires, meters and trims, so a frame that could not have the rack would
        // paint a rack it has no right to describe; it draws nothing and frost asks
        // again. That is a standing offer, not a wait: the beat that comes back is the
        // one the window is already on, and a rack whose body is mid-`flush` is a rack
        // this canvas will catch on the next beat.
        self.on_beat(|ui, rack| ui.draw_frame(rack, ctx, dt));
    }
}

impl RackUi {
    /// The rack for the length of one beat — a frame, an idle poll, a landed file —
    /// handed to `run` together with this canvas.
    ///
    /// The handle is cloned before it is opened, and that is the whole trick of the
    /// seam: the borrow answers to the clone, so `run` gets `&mut self` and `&mut
    /// Runtime` at the same time, which is what a frame needs and what a `RefCell`
    /// standing *inside* `RackUi` could never both lend and keep. One rack is behind
    /// every clone of the handle, and [`Main::frame`] is the door that says whether
    /// this beat is free.
    ///
    /// `None` means the rack was held by something else when the beat came round —
    /// only ever the plugin body taking a lifecycle call, on this same thread. Every
    /// caller here is a hook frost or the driver offers again, so declining is a
    /// skipped beat rather than a lost edit; nothing is queued that does not arrive
    /// twice.
    fn on_beat<R>(&mut self, run: impl FnOnce(&mut Self, &mut Runtime) -> R) -> Option<R> {
        let handle = self.rack.clone();
        let mut rack = handle.frame()?;
        Some(run(self, &mut rack))
    }

    fn draw_frame(&mut self, rack: &mut Runtime, ctx: &mut Context, dt: f32) {
        // The first thing a real frame does is hand its beat to the hosted
        // editors, in the order the plan runs its chain: each panel paints
        // inline here — inside its own message, on this thread — and the
        // present frost makes after this frame carries their newest
        // pictures to the screen on the same retrace. Poking before the
        // canvas has issued anything is deliberate, twice over: the panel
        // is then timed before the rack's own work of this frame entered
        // the GPU, so its measured cost is as close to its own as an
        // inline measurement can be, and its submissions queue ahead of
        // the canvas's instead of behind them. Nobody waits: the panels'
        // swaps issue and return, and this frame's blocking present is the
        // only pacing anywhere in it.
        let plan: Vec<_> = rack.cards.iter().map(|card| card.id).collect();
        self.windows.poke(&plan);
        // The rack's own share of the frame's drawing, timed from here to
        // the last drawn command at the bottom of this call — the amber
        // the `IN` card wears at the chain's head, every downstream bar
        // carrying it onward in green.
        let own_begun = std::time::Instant::now();
        self.ui_load.poll();
        if let Some(window) = ctx.window() {
            self.ui_window = Some(window.id());
            if self.ui_load.refresh_due(std::time::Instant::now()) {
                let monitor = window.current_monitor();
                if monitor != self.ui_monitor {
                    self.ui_load.reset_frames();
                    self.ui_monitor = monitor.clone();
                }
                let refresh = match window.fullscreen() {
                    Some(winit::window::Fullscreen::Exclusive(mode)) => {
                        Some(mode.refresh_rate_millihertz())
                    }
                    _ => monitor.and_then(|monitor| monitor.refresh_rate_millihertz()),
                };
                self.ui_load.set_refresh_rate(refresh);
            }
            self.ui_load.rendering(
                !self.ui_occluded
                    && window.is_minimized() != Some(true)
                    && window.is_visible() != Some(false),
            );
        }
        self.ui_load.frame(std::time::Instant::now());
        // The frame budget the editors' meter reads: the frame the loop
        // actually got — the reciprocal of the delivered fps the header
        // publishes — so a paint is a share of the frame it really shared,
        // settled long before any card draws.
        let frame_ms = self.ui_load.frame_ms();
        // The render meters stack along the chain, as the audio bar over
        // each of them already does — and the chain starts at `IN`, which
        // is exactly where the rack's own pass belongs: it is the work
        // every frame carries before any plugin paints, worn amber on the
        // IN card and joining every bar downstream as green. Every card
        // wears the bar, open or closed: a closed editor adds no amber
        // and nothing to the stack, but the chain still runs through the
        // card, so its green shows the work the frame had already spent
        // arriving there — the same reading the OUT card has always
        // carried. An open plugin adds its editor's reported paint in
        // amber; the OUT card ends the walk carrying the whole stack in
        // green and no amber of its own, for the rack's cost is counted
        // once, at the head. Plan order is the chain order; the sum
        // walks it.
        #[cfg(target_os = "macos")]
        {
            let mut child_work = 0u64;
            for card in &rack.cards {
                let sample = if self.hosted {
                    self.frames.sample_paint(card.id)
                } else {
                    self.windows.sample_paint(card.id)
                };
                self.timing_meters.entry(card.id).or_default().editor_paint =
                    sample.map(|(paint, micros)| {
                        child_work = child_work.saturating_add(micros);
                        paint
                    });
            }
            // This Rack's own draw publishes separately. Pass only the child
            // delta up so the outer Rack counts each editor's work once.
            if self.hosted
                && child_work > 0
                && let Some(panel) = (self.panel_window)()
            {
                nice_common::report_editor_work(&panel, child_work);
            }
        }
        let mut stacked = self.render_paint.average_ms;
        let head = self.timing_meters.entry(INPUT_JACK).or_default();
        head.editor_paint = Some(self.render_paint);
        head.editor_incoming = Some(0.0);
        for card in &rack.cards {
            if let Some(meter) = self.timing_meters.get_mut(&card.id) {
                meter.editor_incoming = Some(stacked);
                if let Some(paint) = meter.editor_paint {
                    stacked += paint.average_ms;
                }
            }
        }
        if let Some(master) = self.timing_meters.get_mut(&NodeId(MASTER_WIRE_KEY)) {
            master.editor_paint = None;
            master.editor_incoming = Some(stacked);
        }
        self.windows.probe_shell(ctx.window());
        // Ctrl-Z and Ctrl-Shift-Z, or a click on the buttons beside the cog,
        // before anything else reads the keyboard, so a frame spent undoing is
        // not also a frame spent dragging or editing a number the undo has
        // just taken back. The key is only noted on the event stream; the step
        // itself runs here, where audio may be stopped.
        if self.settings_page
            || self.choosing.is_some()
            || self.gain_input.focused()
            || self.drag.is_some()
            || self.mark_drag.is_some()
        {
            self.history_pending.clear();
        } else if !rack.busy()
            && let Some(direction) = self.history_pending.take()
        {
            self.apply_history(rack, direction);
        }
        // Every wire the rack carries gets its meter here, before anything is
        // drawn, so a clip shows up on a stub nobody has ever clicked. A wire
        // whose card came out of the settings file is born at the trim the rack
        // saved for it, which is the only gain a rack can know before its
        // audio has run a block.
        watch_wires(
            &mut self.wire_meters,
            // The cards' wires, and the two jacks' own: the input keyed
            // `0` and the output keyed `u64::MAX` get their meters here
            // too, born knowing the saved trim like any card wire knows
            // its own.
            rack.cards
                .iter()
                .map(|card| card.id.0)
                .chain(std::iter::once(INPUT_JACK.0))
                .chain(std::iter::once(MASTER_WIRE_KEY)),
            |id, side| rack.trim(id, side),
            |key| rack.wires.gain_of(key),
            |id, side| rack.open_circuit(id, side),
            |id, side| rack.hot(id, side),
            now(),
        );
        self.timing_meters.retain(|id, _| {
            id.0 == MASTER_WIRE_KEY || rack.cards.iter().any(|card| card.id == *id)
        });
        // Asking a card about its solver is a parameter query into a live
        // plugin — a rescan of its list — so it rides a quarter-second beat
        // like the nested widths do, not every frame. A card that was not
        // asked keeps the answer its meter already holds rather than
        // inventing a zero nobody measured.
        for card in &rack.cards {
            let bypassed = rack.bypassed(card.id.0);
            rack.wires.set_bypassed(card.id, bypassed);
            rack.wires.set_paused(card.id, rack.paused(card.id.0));
            if bypassed {
                for side in [false, true] {
                    if let Some(meter) = self.wire_meters.get_mut(&(card.id.0, side)) {
                        meter.open = false;
                    }
                }
            }
            self.timing_meters.entry(card.id).or_default().summary = rack.timings.summary(card.id);
            let sample = rack.timings.sample(card.id);
            if std::env::var_os("NICE_EDITOR_TRACE").is_some()
                && sample.is_some_and(|t| t.total() >= 1.0)
            {
                // One line a second while overruns land, naming where the
                // block's wall time sat: `before` is every card ahead in the
                // chain, `card` is this one's own span. A stall upstream
                // shows big before on every card; the culprit shows big card.
                use std::sync::atomic::{AtomicU64, Ordering};
                static LAST: AtomicU64 = AtomicU64::new(0);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                if LAST.swap(now, Ordering::Relaxed) + 1000 <= now {
                    let t = sample.unwrap();
                    eprintln!(
                        "[timing] overrun: card {:?} (id {}) before {:.2} + card {:.2}",
                        card.name, card.id.0, t.incoming, t.added
                    );
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.timing_meters.entry(card.id).or_default().editor_paint =
                    self.windows.paint(card.id);
            }
            self.timing_meters.entry(card.id).or_default().tick(
                rack.timings.average_sample(card.id),
                sample,
                dt,
                rack.paused(card.id.0),
            );
            // The worst block of the last second, per card: the lifetime
            // peak in the tooltip says what ever happened, this says what
            // has been happening, which is the tense a crack in the audio
            // is asked about.
            self.timing_meters.entry(card.id).or_default().worst =
                rack.timings.recent_worst(card.id);
        }
        // The asking itself walks its own short list: the question borrows
        // the whole rack, and a borrow that wants the cards it is asking
        // about is a borrow that cannot outlive the loop over them. A
        // bypassed card is not asked: its solver may still be processing,
        // but it is no longer in anyone's signal path, and the meter says
        // nothing rather than quoting a bystander.
        if self
            .solver_asked
            .is_none_or(|last| now().saturating_sub(last) >= 250)
        {
            self.solver_asked = Some(now());
            let mut hardest: Option<(f32, f32)> = None;
            let ids: Vec<(NodeId, bool)> = rack
                .cards
                .iter()
                .map(|card| (card.id, rack.bypassed(card.id.0)))
                .collect();
            for (id, bypassed) in ids {
                let ledger = (!bypassed).then(|| rack.solver_ledger(id)).flatten();
                if let Some(meter) = self.timing_meters.get_mut(&id) {
                    meter.solver = ledger;
                }
                if let Some(solved) = ledger {
                    // The master wears the hardest solver among its cards:
                    // the rack's solver story is its worst card's story,
                    // and averaging across cards would hide the one that
                    // is actually running.
                    hardest = Some(match hardest {
                        Some((mean, worst)) => (mean.max(solved.0), worst.max(solved.1)),
                        None => solved,
                    });
                }
            }
            // Said only on the beat that asked: on the frames between, the
            // header wears the answer the last asking gave rather than a
            // gap where no asking happened.
            self.ledger_solver = hardest;
        }
        self.ledger_ring = rack.output_fill();
        // The `IN` card wears a DSP bar as its own, fed by the head card's
        // incoming: the block's own clock says how long it spent delivering
        // the input before the first plugin saw a sample. The head is the
        // first card in the list, which the load-time arrange and every edit
        // since have kept equal to the order the signal flows in.
        let head_load = input_load(
            rack.cards
                .first()
                .and_then(|head| rack.timings.average_sample(head.id)),
        );
        self.timing_meters
            .entry(INPUT_JACK)
            .or_default()
            .tick(head_load, None, dt, false);
        // Measure the complete graph through final mixing/output copies, rather
        // than estimating it from the last plugin's cumulative timestamp.
        let master = self
            .timing_meters
            .entry(NodeId(MASTER_WIRE_KEY))
            .or_default();
        master.summary = rack.timings.graph_summary();
        let (overflows, dropouts, stale, gaps, xruns) = rack.transport_faults();
        // The tally rides to the status sentence with the frame's other
        // transport facts; `graphed()` is the fact that a transport is
        // open at all, either road — no transport, no tally.
        self.xruns = rack.graphed().map(|_| xruns);
        master.overflows = Some(overflows);
        master.dropouts = Some(dropouts);
        master.stale = Some(stale);
        master.gaps = Some(gaps);
        master.graphed = rack.graphed();
        // The graph's own worst of the last second, and the ring the
        // device last drained: the master reads the whole chain's clock,
        // and the chain's distance from silence is the master's number
        // before it is any card's.
        master.worst = rack.timings.graph_recent_worst();
        master.ring = rack.output_fill();
        // The kept answer, not the local: the tooltip opens whenever the
        // pointer asks, and three quarters of frames are not the frame
        // that asked.
        master.solver = self.ledger_solver;
        // The UI loop's own health, on the same hover as the audio
        // ledger: the UI thread's CPU share, the pace its frames actually
        // arrived at, and the display-rate frames the load clock says
        // arrived late — the parts of a frame that live past every
        // in-process clock, met by the render line's "what we spent" with
        // the loop's "what we missed". The numbers as such: the tooltip
        // lays this row out in the same fixed columns the header wears.
        master.gui_line = Some(self.ui_load.ledger());
        master.tick(
            rack.timings.graph_average_sample(),
            rack.timings.graph_sample(),
            dt,
            false,
        );
        let (w, h) = ctx.size();
        let mouse = ctx.mouse_position();
        // A file drag in from the shell produces no cursor events on X11 — the
        // window server confines the pointer to the drag icon the source draws
        // — so the drop position comes from the live OS cursor instead. The
        // query costs a round trip to that server, so it only runs on a frame
        // that needs it: one with a drag in flight, or one carrying a drop
        // whose landing point has not been taken yet. Both users are here —
        // the loop below and `preview_mouse` further down.
        let native_mouse = if self.external_drag || self.drops.iter().any(|drop| !drop.captured) {
            ctx.window()
                .and_then(|window| rack_window_input::cursor(window, window.scale_factor() as f32))
                .or(mouse)
        } else {
            mouse
        };
        for drop in &mut self.drops {
            if !drop.captured {
                drop.point = native_mouse;
                drop.captured = true;
            }
        }
        // The caption is rebuilt every frame from three facts — the preset
        // the rack wears, whether the undo stack holds work, and what the
        // rack last said — because all three can change without any notice
        // to give, and a title bar that is only updated when someone thinks
        // of it is a title bar that lies.
        // While a walk is underway the caption names both sides, the way
        // every panel's status line does: a player should see what the
        // space bar is standing between.
        let worn = match self.compare.sides() {
            Some((a, b)) if self.compare.comparing() => Some(format!("{a} \u{21c4} {b}")),
            _ => rack.preset_name.clone(),
        };
        // The last fact comes from [`RackUi::said`], where the rack keeps it,
        // and a clock on those words would be a lie: the reason a load
        // failed is not a secret four seconds later, and a title bar that
        // dropped it while it was still true would disagree with the rack it
        // describes.
        //
        // Only the standalone owns its window, and only its owner gets a
        // title. A hosted rack says the same words on its own canvas, under
        // the icon group — see the frame's end. One sentence, said once: the
        // mouth is chosen here, and never both.
        if !self.hosted
            && let Some(window) = ctx.window()
        {
            window.set_title(&caption(
                worn.as_deref(),
                self.history.can_undo(),
                Self::said(rack),
                self.xruns,
            ));
        }
        if ctx.close_requested() {
            rack.close();
        }
        if rack.closing && rack.stopped() {
            ctx.exit();
            return;
        }
        let size = (w as u32, h as u32);
        if self.size != Some(size) {
            self.size = Some(size);
            // Only the standalone owns a settings file. A hosted editor's
            // window belongs to its host, even when that host is another Rack.
            if let Some(path) = &rack.persistence_path {
                let geometry = nice_common::WindowGeom {
                    x: None,
                    y: None,
                    width: w,
                    height: h,
                };
                if let Err(error) = Settings::save_window_to(path, geometry) {
                    rack.message = error;
                }
            }
        }
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let press = down && !self.pressed;
        let released = !down && self.pressed;
        if press || released {
            self.history.break_gesture();
        }
        self.pressed = down;
        let overlay_clicked = press;
        // While the dB editor stands, a press belongs to it alone: the
        // field's own mouse handling places the caret, or the editor
        // lifecycle below commits or drops the draft — and the rack
        // never also selects or drags something underneath the field.
        let editor_open = self.gain_edit.is_some() && self.overlay.is_none();
        // While a preset list or the name field stands, the canvas hears no
        // clicks: the press that dismisses a dropdown is not also a press on
        // the card the dropdown happens to cover. The saver's own flow reads
        // the raw `press` where it draws, last, above everything.
        let clicked = press && self.overlay.is_none() && !editor_open && !self.saver.active();
        // The right button is the rack's other hand, and it is tracked on its
        // own so that breaking a wire neither selects a card nor disturbs a
        // drag in progress: left-drag still moves cards and still nothing else,
        // and a right-click beside a card being dragged breaks nothing. While a
        // plugin's window covers the rack, or the dB editor is taking the
        // keyboard, the button does nothing at all.
        let right_down = ctx.mouse_button_down(frost::MouseButton::Right);
        let broke = right_down
            && !self.pressed_right
            && self.overlay.is_none()
            && !editor_open
            && self.choosing.is_none();
        self.pressed_right = right_down;
        // The middle button is the rack's third hand, and it is quieter than
        // the other two: one gesture, the phase flip on a meter face, and it
        // is tracked on the press for the same reason the break is. The
        // guards are the right hand's — nothing happens behind an overlay,
        // an editor or a preset field, and not while a card is in hand.
        let middle_down = ctx.mouse_button_down(frost::MouseButton::Middle);
        let flipped = middle_down
            && !self.pressed_middle
            && self.overlay.is_none()
            && !editor_open
            && self.choosing.is_none()
            && self.drag.is_none()
            && self.gain_drag.is_none()
            && !self.saver.active();
        self.pressed_middle = middle_down;
        if self.surg_page {
            // The ward panel takes the whole window the way the settings
            // page does: while it reads, the canvas hears nothing, and
            // the frame returns from here.
            self.ward_page(rack, ctx, clicked, w, h, mouse);
            return;
        }
        if self.settings_page {
            // The page's draft, and its record of what the machine's audio is. A
            // rack that opened devices reads this machine's file, because that file
            // is where its last choice was written down. A hosted rack answers with
            // nothing of the sort: the file in the working directory belongs to
            // whoever stood here last, and the page it is handed has no device rows
            // on it — so naming a driver and two devices in its draft would be
            // painting an audio stream this rack neither owns nor could open.
            let saved = if self.hosted {
                Settings::default()
            } else {
                Settings::load().0
            };
            let panel = self.settings.get_or_insert_with(|| {
                let mut panel = AudioPanel::new(saved.clone(), rack.applied.clone(), saved, false)
                    // The rack opens through `audio_io::open` and its own
                    // graphed fork: both honour the fixed cushion, so the
                    // page may ask for it.
                    .cushioned();
                panel.scope = self.settings_scope;
                panel.refresh();
                panel
            });
            panel.applied = if !rack.busy()
                && !rack.audio_running()
                && rack
                    .applied
                    .backend
                    .as_deref()
                    .is_some_and(|backend| backend != "dummy")
            {
                Settings::default()
            } else {
                rack.applied.clone()
            };
            // The panel shows the transport's live block size whenever the
            // draft agrees with what is applied on JACK; the standalone
            // plugins stamp their own pump quantum there, and this is the
            // rack's turn at the same slot: the trial size the running
            // transport was opened with. Without it the panel answers with
            // the server's own period (`buffer_pref`) instead, which made a
            // successfully applied request look like it had reverted to the
            // JACK server's frames on the next look.
            panel.live_frames = rack
                .audio_running()
                .then_some(rack.applied.period_size)
                .flatten();
            // The rack's own settings, below the audio block. Which rows they are
            // depends on who owns the audio: see [`extra_rows`].
            let extras = extra_rows(rack, self.hosted);
            let runtime = &mut *rack;
            let event = panel.process(
                ctx,
                &self.font,
                clicked,
                extras,
                Some(nice_common::WindowGeom {
                    x: None,
                    y: None,
                    width: w,
                    height: h,
                }),
                !runtime.busy(),
                |settings| runtime.apply(settings),
            );
            // The rows below the audio block, answered by their index in the order
            // [`extra_rows`] lays them out. A pick of a row's default arrives as no
            // value at all — the page keeps an unset setting unspoken — which is how
            // a rack picked up at -12 finds its way back to -60, and how an end gets
            // back to the width it has always been wired at. Anything unparseable is
            // refused by the runtime, which leaves the setting where it was.
            if let Some(Event::ExtraPicked(index, raw)) = &event {
                match *index {
                    0 => {
                        let gate = raw
                            .as_deref()
                            .and_then(|text| text.parse::<f32>().ok())
                            .unwrap_or(crate::METER_GATE_DEFAULT_DB);
                        rack.set_meter_gate(gate);
                    }
                    // The two ends, and one rewiring for either: the ask carries the
                    // width that did not change as well, because the chain is wired
                    // as a pair of ends and not one at a time.
                    1 | 2 => {
                        let asked = raw.as_deref().and_then(crate::width_of);
                        let preferences = &rack.applied.preferences;
                        let (input, output) = match *index {
                            1 => (asked, preferences.output_width),
                            _ => (preferences.input_width, asked),
                        };
                        // A rack that cannot wire the ends it was asked for says so
                        // in the rack's own voice, which is the caption's and, when
                        // there is no caption to write on, the canvas line's.
                        if let Err(why) = rack.set_ends(input, output) {
                            rack.message = why;
                        }
                    }
                    _ => {}
                }
            }
            if matches!(event, Some(Event::Back | Event::Applied)) {
                self.settings_page = false;
                self.settings = None;
            }
            return;
        }
        if !rack.busy()
            && self.overlay.is_none()
            && self.choosing.is_none()
            && let Some(Dropped { path, point, .. }) = self.drops.pop_front()
        {
            let groups = groups(&rack.cards);
            let canvas =
                structured_canvas(&rack.cards, w, h, self.scroll, self.vertical, rack.route());
            let geometry = canvas
                .as_ref()
                .map(|c| c.frame.clone())
                .unwrap_or_else(|| geometry(&groups, w, h, self.scroll, self.vertical));
            let drop_forks = canvas
                .as_ref()
                .map(|c| c.fork_targets(None))
                .unwrap_or_else(|| fork_marks(&groups, &geometry.slots, geometry.flow, None));
            // Every run has to be able to say what it carries: a card aimed
            // at a wire is answered with that wire's width, so the runs are
            // built with the jacks they hand out — every card's own output,
            // and the rack's `IN` handing out what its input carries.
            let route = rack.route();
            let jacks = hands_out(&rack.cards, route.input);
            let drop_runs = canvas
                .as_ref()
                .map(|c| c.run_targets(None))
                .unwrap_or_else(|| wire_runs(&groups, &geometry, None, &jacks));
            let placement = target_at(
                point.or(mouse),
                &geometry.slots,
                None,
                &DropZones {
                    joins: &drop_forks,
                    runs: &drop_runs,
                },
                geometry.top,
                geometry.bottom,
                w,
            );
            let placement = self.canonical_drop(rack, placement, None);
            // The aim carries a promise about width that has to be kept: the
            // wire a card is aimed at carries one, whether or not a conversion
            // circle stands on it and splits it into halves of different
            // widths. It is read here, off the aim and the circle's seat,
            // because a plugin's own widths are not readable until its file has
            // been loaded — which is the next line of this block, and the first
            // moment the promise can be checked against anything.
            let marks = match rack.junctions() {
                Some(found) => canvas
                    .as_ref()
                    .map(|c| c.marks(&found))
                    .unwrap_or_else(|| width_marks(&found, &groups, &geometry)),
                None => Vec::new(),
            };
            let want = placement.and_then(|target| {
                chain_split(
                    &target,
                    point.or(mouse),
                    &drop_runs,
                    &marks,
                    &self.mark_offsets,
                )
                .map(|(want, _)| want)
                .or_else(|| {
                    // The empty rack's lone wire is no run the flow canvas
                    // offers — a placement hangs off a card, and that stretch
                    // has none — but it is a wire with a width like any other,
                    // and its width is what the rack's own input carries.
                    (target.card == INPUT_JACK || target.card.0 == MASTER_WIRE_KEY)
                        .then_some(route.input)
                })
            });
            if !is_clap(&path) {
                rack.message = "Drop a CLAP file or .clap bundle".into();
            } else {
                match (self.loader)(&path) {
                    Ok(entry) => match entry.descriptors() {
                        Ok(descriptors) if descriptors.len() == 1 => self.add(
                            rack,
                            Choosing {
                                entry,
                                path,
                                descriptors,
                                placement,
                                want,
                            },
                            0,
                        ),
                        Ok(descriptors) if descriptors.is_empty() => {
                            rack.message = "This CLAP entry contains no plugins".into()
                        }
                        Ok(descriptors) => {
                            self.choosing = Some(Choosing {
                                entry,
                                path,
                                descriptors,
                                placement,
                                want,
                            })
                        }
                        Err(error) => rack.message = error,
                    },
                    Err(error) => rack.message = error,
                }
            }
        }
        ctx.text(
            -w / 2.0 + 110.0,
            h / 2.0 - 36.0,
            &self.font,
            "NICE RACK",
            28.0,
            650.0,
            style::TEXT,
            0.2,
        );
        let gx = w / 2.0 - 30.0;
        let gy = toolbar_line(h);
        // Undo and redo, to the left of the cog and on its line, so the three
        // read as one group of window tools — and clickable, because a chord
        // is not available to everyone and not every rack sits under hands
        // that know it. The pair is the one every panel in this family draws
        // and answers the same way: dim while its own half of the stack is
        // empty, since a button that would only say "nothing to undo" is a
        // message, not a button.
        let arrows =
            nice_common::history::buttons::Pair::toolbar([gx - 84.0, gy], Default::default());
        // Thread CPU includes editor callbacks outside this rack's render
        // callback, while its OS clock excludes idle/presentation sleeping.
        // The line is the ledger's own — UI loop, solver, and output ring,
        // each field in a column reserved for its longest possible words —
        // so the header's one live line stands still while its digits
        // move: a number crossing into new digits moves only its own
        // column, never the words reading beside it.
        let mut line = ledger::ui_line(&self.ui_load.ledger());
        if let Some(extra) = ledger::solver_line(self.ledger_solver) {
            line.join(extra);
        }
        if let Some(extra) = ledger::ring_line(self.ledger_ring.map(|(fill, lowest, cushion)| {
            (fill as f64 / cushion as f64, lowest as f64 / cushion as f64)
        })) {
            line.join(extra);
        }
        let title_end =
            -w / 2.0 + 110.0 + ctx.text_width(&self.font, "NICE RACK", 28.0, 650.0) / 2.0;
        let tools_left = nice_common::presets::positions(&arrows)[0][0] - arrows.touch;
        // The ward's toggle stands at the left end of the window tools.
        // It is a word, not an icon — the icon font keeps its five glyphs
        // for the arrows and the disk, and SURG is the word the mode is
        // named by; it wears the ward's amber while a page is open, an
        // aim is latched, or a session is reading.
        let surg_x = tools_left - 46.0;
        let available = (surg_x - 46.0 - title_end).max(0.0);
        let label_width = line.width(ctx, &self.font, 14.0, 600.0).max(1.0);
        let label_scale = (available / label_width).min(1.0);
        let load_x = (title_end + tools_left) / 2.0;
        if available > 0.0 {
            line.draw(
                ctx,
                &self.font,
                load_x - label_width * label_scale / 2.0,
                gy,
                14.0 * label_scale,
                600.0,
                style::LIVE,
                0.25,
            );
            if self.choosing.is_none()
                && self.overlay.is_none()
                && hit(mouse, load_x, gy, label_width * label_scale / 2.0, 12.0)
            {
                let mut lines = vec![
                    "UI CPU: this thread, including editor callbacks; 100% = one core.",
                    "0.5 s average; excludes sleeping, GPU and other threads.",
                    "fps: frames this window delivered per second, over the same 0.5 s.",
                    "Late@Hz: slots missed in the last half second, against the beat",
                    "the frames prove — a display past its reported rate is read at",
                    "the faster one. A healed stall goes dark; a slept frame is no",
                    "miss. Includes scheduling delays, not xruns.",
                ];
                if self.ledger_ring.is_some() {
                    lines.extend([
                        "ring: frames standing in the output queue as the device last",
                        "came around, and the lowest that margin reached in the current",
                        "window — both against the cushion the transport steers toward.",
                        "A sagging low is a coming crack, heard here before the",
                        "dropouts counter has a single one to report.",
                    ]);
                }
                if self.ledger_solver.is_some() {
                    lines.extend([
                        "solver: the Face model's Newton passes per tick — the mean of",
                        "about the last half second, and the worst tick held for two.",
                        "A bend rides the mean up; a settled box rides it down.",
                    ]);
                }
                let half = (w / 2.0 - 12.0).min(245.0);
                let widest = lines
                    .iter()
                    .map(|line| ctx.text_width(&self.font, line, 11.0, 550.0))
                    .fold(1.0_f32, f32::max);
                let tip_size = 11.0 * ((2.0 * half - 12.0) / widest).min(1.0);
                let top = gy - 31.0 - 16.0 * (lines.len() - 1) as f32;
                ctx.rectangle(
                    0.0,
                    (top - 10.0 + gy - 11.0) / 2.0,
                    half,
                    (gy - 11.0 - (top - 10.0)) / 2.0,
                    style::BACKDROP,
                    0.9,
                );
                for (row, line) in lines.iter().enumerate() {
                    ctx.text(
                        0.0,
                        gy - 31.0 - row as f32 * 16.0,
                        &self.font,
                        *line,
                        tip_size,
                        550.0,
                        style::TEXT,
                        0.91,
                    );
                }
            }
        }
        arrows.draw(ctx, &self.icons, &self.history, mouse);
        // The two preset icons that stand with the arrows answer here, and
        // are drawn by the saver's own chrome pass at the frame's end: the
        // disk dims to an empty ink while the undo stack holds nothing worth
        // keeping — a save that could only say "nothing has changed" is a
        // message, not a button — and a press on either is taken before
        // anything under the icon can answer.
        self.save_hot = self.history.can_undo()
            && mouse.is_some_and(|at| nice_common::presets::Saver::save_hit(&arrows, at));
        self.load_hot = mouse.is_some_and(|at| nice_common::presets::Saver::load_hit(&arrows, at));
        if clicked
            && self.choosing.is_none()
            && let Some(at) = mouse
        {
            if nice_common::presets::Saver::save_hit(&arrows, at) {
                self.saver.open();
            } else if nice_common::presets::Saver::load_hit(&arrows, at) {
                self.saver.open_load();
            }
        }
        if clicked
            && self.choosing.is_none()
            && let Some(at) = mouse
            && let Some(direction) = arrows.press(&self.history, at)
        {
            // Asked for, not done: the step runs at the top of the next frame,
            // through the same door the chord uses, where the rack is allowed
            // to stop the audio it has to rebuild.
            self.history_pending.note(direction);
        }
        let ward_lit =
            self.surg_page || self.surg_aim || rack.surg.state() != crate::surg::State::Idle;
        let surg_hot = self.choosing.is_none() && hit(mouse, surg_x, gy, 26.0, 11.0);
        ctx.rectangle(
            surg_x,
            gy,
            26.0,
            11.0,
            if surg_hot {
                style::PANEL_HOVER
            } else {
                style::PANEL
            },
            0.2,
        );
        ctx.text(
            surg_x,
            gy,
            &self.font,
            "SURG",
            14.0,
            650.0,
            if ward_lit { style::AMBER } else { style::LIVE },
            0.25,
        );
        if clicked && surg_hot {
            self.surg_page = true;
            self.settings_page = false;
            self.drag = None;
            // Like the cog's: the page owns the window, and a dB editor
            // would have no corner left to draw in.
            self.gain_edit = None;
            self.gain_input.set_focus(false);
            return;
        }
        let cog = hit(mouse, gx, gy, 18.0, 18.0);
        ctx.text(
            gx,
            gy,
            &self.icons,
            nice_common::fonts::ICON_SETTINGS,
            nice_common::fonts::TOOLBAR_ICON_SIZE,
            400.0,
            if cog { style::AMBER } else { style::LIVE },
            0.2,
        );
        if clicked && cog && self.choosing.is_none() {
            self.settings_page = true;
            self.settings_scope = self.page_for(PageScope::All);
            self.settings = None;
            self.drag = None;
            // The settings page takes the whole window; an open dB
            // editor would have no card corner left to draw in.
            self.gain_edit = None;
            self.gain_input.set_focus(false);
            return;
        }
        let groups = groups(&rack.cards);
        let content_width = crate::runtime::flow(&rack.cards).map_or_else(
            |_| (groups.iter().map(|g| stage_width(g)).sum::<usize>() + 2) as f32 * COLUMN_STEP,
            |root| flow_canvas::Canvas::content_width(&root),
        );
        let max_scroll = (content_width + 320.0 - w).max(0.0);
        let previous =
            structured_canvas(&rack.cards, w, h, self.scroll, self.vertical, rack.route())
                .map(|c| c.frame)
                .unwrap_or_else(|| geometry(&groups, w, h, self.scroll, self.vertical));
        // The wheel has exactly one gesture on this canvas, and it belongs
        // to the meter under the pointer: a notch turns that wire's trim
        // by a tenth of a dB — the same number the corner prints and the
        // drag turns, so the wheel is a third hand on the same screw and
        // the meter need not be opened for it. Over nothing the wheel is
        // silent: the trips it once made - sideways along the rack, and
        // down the glass when the rack grew taller than the window - are
        // the left button's now, one grab on empty ground that walks the
        // canvas in both directions at once.
        let wheel = ctx.mouse_wheel();
        if wheel != 0.0
            && self.drag.is_none()
            && self.overlay.is_none()
            && !self.saver.active()
            && let Some((id, side)) = meter_under(mouse, &previous, w, |id, side| {
                !rack.bypassed(id)
                    && self
                        .wire_meters
                        .get(&(id, side))
                        .is_some_and(|meter| meter.open)
            })
        {
            let to = (rack.trim(id, side).unwrap_or_default() + wheel.signum() * 0.1)
                .clamp(-crate::TRIM_DB, crate::TRIM_DB);
            self.set_trim(rack, id, side, to);
        }
        if self.drag.is_some()
            && down
            && let Some([x, y]) = mouse
        {
            let horizontal = if x > w / 2.0 - 35.0 {
                1.0
            } else if x < -w / 2.0 + 35.0 {
                -1.0
            } else {
                0.0
            };
            let vertical = if y < previous.bottom + 25.0 {
                1.0
            } else if y > previous.top - 25.0 {
                -1.0
            } else {
                0.0
            };
            self.scroll =
                (self.scroll + horizontal * dt.clamp(0.0, 0.1) * 350.0).clamp(0.0, max_scroll);
            self.vertical = (self.vertical + vertical * dt.clamp(0.0, 0.1) * 250.0)
                .clamp(0.0, previous.max_vertical);
        }
        self.scroll = self.scroll.clamp(0.0, max_scroll);
        let canvas = structured_canvas(&rack.cards, w, h, self.scroll, self.vertical, rack.route());
        let layout = canvas
            .as_ref()
            .map(|c| c.frame.clone())
            .unwrap_or_else(|| geometry(&groups, w, h, self.scroll, self.vertical));
        // The route the rack is wired against, read once a frame like the
        // meter gate: it is what the two endpoint cards say, and it is how
        // wide the wire into the first card and out of the last one is
        // drawn. Everything between the two cards keeps the width the card
        // beside it has, which is the engine's own rule for the graph.
        let route = rack.route();
        // The middle button's one gesture: a press on a meter's face — the
        // collapsed stub, the opened track or the corner readout — flips
        // that terminal's phase. It asks the same question the wheel asks,
        // so the text field belongs to the flip as it belongs to the trim:
        // the field is the meter's own. The right hand's grammar is left
        // entirely alone: meter bypasses, wire breaks, card pauses, exactly
        // as the fingers already know. A card's two ends are separate
        // meters, so the pair that answers first owns the flip; the rack's
        // two jacks have a stub each as well, keyed the way every other
        // wire decision keys them.
        let polarity_target = if flipped {
            meter_under(mouse, &layout, w, |id, side| {
                !rack.bypassed(id)
                    && self
                        .wire_meters
                        .get(&(id, side))
                        .is_some_and(|meter| meter.open)
            })
        } else {
            None
        };
        if let Some((id, side)) = polarity_target {
            self.toggle_polarity(rack, id, side);
        }
        let bypass_target = if broke && self.drag.is_none() && self.gain_drag.is_none() {
            layout
                .slots
                .iter()
                .filter(|slot| visible(slot, layout.top, layout.bottom, w))
                .find(|slot| {
                    [false, true].into_iter().any(|side| {
                        let expanded = !rack.bypassed(slot.id.0)
                            && self
                                .wire_meters
                                .get(&(slot.id.0, side))
                                .is_some_and(|meter| meter.open);
                        meter_hit(mouse, slot.x, slot.y, side, expanded)
                    })
                })
                .map(|slot| slot.id.0)
        } else {
            None
        };
        if let Some(id) = bypass_target {
            self.toggle_bypass(rack, id);
        }

        let pause_target = if broke
            && bypass_target.is_none()
            && self.drag.is_none()
            && self.gain_drag.is_none()
        {
            layout
                .slots
                .iter()
                .find(|slot| {
                    visible(slot, layout.top, layout.bottom, w)
                        && hit(mouse, slot.x, slot.y, CARD_WIDTH / 2.0, TRACK_HALF)
                })
                .map(|slot| slot.id.0)
        } else {
            None
        };
        if let Some(id) = pause_target {
            self.toggle_pause(rack, id);
        }
        // The width conversions the engine wired for the cards as they stand,
        // seated on the wires that carry them. Worked out before any wire is
        // drawn or broken: a circle stands on a wire, so a right-click has to
        // be able to choose between the two, and the same frame that finds
        // the break has to know whether a circle is in the way.
        let marks = match rack.junctions() {
            Some(found) => canvas
                .as_ref()
                .map(|c| c.marks(&found))
                .unwrap_or_else(|| width_marks(&found, &groups, &layout)),
            None => Vec::new(),
        };
        // Where every circle stands this frame, read once: the break guards,
        // the pickup and a held drag all want the same point, and the point is
        // needed before the offsets below are allowed to move.
        let stood = marks
            .iter()
            .map(|mark| (mark, mark.centre(&self.mark_offsets)))
            .collect::<Vec<(&WidthMark, [f32; 2])>>();
        let on_mark = stood
            .iter()
            .any(|(_, at)| hit(mouse, at[0], at[1], MARK_HIT, MARK_HIT));
        // A circle slides along the wire it stands on and nowhere else: the
        // conversion itself stays exactly where the engine wired it, and the
        // mark only ever gets moved out of the way of something it happens to
        // cover. The nudge is remembered against the node the compiled graph
        // named the conversion by, and dropped as soon as that graph stops
        // describing one, so nothing is carried over from a rack that no
        // longer needs it. A circle whose wire has grown too short to hold it
        // is not drawn at all, which is what drops a held mark the moment its
        // wire goes.
        self.mark_drag = self
            .mark_drag
            .filter(|(id, ..)| marks.iter().any(|mark| mark.id == *id));
        if let (Some(point), true) = (mouse, down) {
            if let Some((id, grab, base)) = self.mark_drag {
                if let Some((mark, _)) = stood.iter().find(|(mark, _)| mark.id == id) {
                    let offset = base + (mark.along(point) - grab);
                    self.mark_offsets.insert(id, offset);
                }
            } else if clicked
                && self.drag.is_none()
                && self.choosing.is_none()
                && let Some((mark, _)) = stood
                    .iter()
                    .find(|(_, at)| hit(mouse, at[0], at[1], MARK_HIT, MARK_HIT))
            {
                self.mark_drag = Some((
                    mark.id,
                    mark.along(point),
                    self.mark_offsets.get(&mark.id).copied().unwrap_or_default(),
                ));
            }
        } else {
            self.mark_drag = None;
        }
        self.mark_offsets
            .retain(|id, _| marks.iter().any(|mark| mark.id == *id));
        // Hit-testing above is one frame behind on purpose: the frame that
        // picks a circle up reports the position it was drawn at, which is the
        // only position the operator had seen when they pressed.
        // A left press on nothing at all owns the canvas itself: the rack
        // travels with the pointer from the press point, sideways and up
        // and down at once — the canvas' only trip, since the wheel gave
        // both of its old journeys up to the meters it trims. A press
        // that never travelled is a click on the canvas, and its twin,
        // close enough to be the same thought, puts the view back where
        // it started.
        if let Some((grab, s0, v0, moved)) = self.pan {
            if down {
                if let Some(at) = mouse {
                    let (scroll, vertical) =
                        canvas_drag(grab, at, (s0, v0), (max_scroll, previous.max_vertical));
                    self.scroll = scroll;
                    self.vertical = vertical;
                    let travelled = (at[0] - grab[0]).hypot(at[1] - grab[1]) > 5.0;
                    self.pan = Some((grab, s0, v0, moved || travelled));
                }
            } else {
                self.pan = None;
                if !moved {
                    let now = std::time::Instant::now();
                    if self.empty_click.is_some_and(|at| {
                        now.duration_since(at) <= std::time::Duration::from_millis(350)
                    }) {
                        self.scroll = 0.0;
                        self.vertical = 0.0;
                        self.empty_click = None;
                        rack.message = "the view is back at the start of the rack".to_string();
                    } else {
                        self.empty_click = Some(now);
                    }
                }
            }
        } else if clicked
            && self.choosing.is_none()
            && !mouse.is_some_and(|p| (p[1] - gy).abs() < 26.0)
            && !on_mark
            && !layout
                .slots
                .iter()
                .chain([layout.input, layout.output].iter())
                .any(|slot| {
                    hit(
                        mouse,
                        slot.x,
                        slot.y,
                        CARD_WIDTH / 2.0 + STUB_GAP + STUB_HALF,
                        TRACK_HALF,
                    )
                })
        {
            self.pan = mouse.map(|at| (at, self.scroll, self.vertical, false));
        }
        // The rack's own `OUT` card: it stands one column right of every
        // card in the rack, and its input stub carries the master meter.
        // Worked out before any of the wiring, and before the corner
        // readouts are looked for: the card carries the master output
        // meter, whose trim corner moves with it, and a double-click on it
        // has to find the live column. An empty rack has the card on its
        // own, with nothing feeding it.
        let out = layout.output;
        let out_stub = wire_box_x(out.x, false);
        let out_visible = visible(&out, layout.top, layout.bottom, w);
        let gain_reset = if press {
            let target =
                if self.overlay.is_none() && self.choosing.is_none() && self.gain_drag.is_none() {
                    layout
                        .slots
                        .iter()
                        .filter(|slot| {
                            visible(slot, layout.top, layout.bottom, w)
                                && !rack.paused(slot.id.0)
                                && !rack.bypassed(slot.id.0)
                        })
                        .find_map(|slot| {
                            [false, true]
                                .into_iter()
                                .find(|side| {
                                    let [gx, gy] = gain_center(slot.x, slot.y, *side);
                                    hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
                                })
                                .map(|side| (slot.id.0, side))
                        })
                        // The master trim corner answers a double-click
                        // like any card corner: no card claims the click
                        // here, and the `OUT` card's input corner is a
                        // candidate whenever the card is on screen.
                        .or_else(|| {
                            let [gx, gy] = gain_center(out.x, layout.flow, false);
                            (out_visible && hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H))
                                .then_some((MASTER_WIRE_KEY, false))
                        })
                        // And so is the `IN` card's output corner — the
                        // capture trim, the mirror of the master's.
                        .or_else(|| {
                            let input = layout.input;
                            let [gx, gy] = gain_center(input.x, layout.flow, true);
                            (visible(&input, layout.top, layout.bottom, w)
                                && hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H))
                            .then_some((INPUT_JACK.0, true))
                        })
                } else {
                    None
                };
            self.gain_click.press(target, std::time::Instant::now())
        } else {
            None
        };
        if let Some((id, side)) = gain_reset {
            self.set_trim(rack, id, side, 0.0);
            self.gain_edit = None;
            self.gain_input.set_focus(false);
        }
        // A double-click on the meter face switches the mode that meter
        // reads by, the way a double-click on the corner resets its trim:
        // one face — the stub box, and the open track around it — and its
        // own press-memory, so a click on the number can never pair with a click on the bar. The pair's first press
        // does its ordinary work, a stub opening or a slider grabbed; the
        // second, landing close enough to be the same thought, is spent on
        // the mode instead of on opening, dragging or acknowledging again,
        // and every handler below defers to this answer.
        let mode_toggle = if press {
            let target = if self.overlay.is_none()
                && self.choosing.is_none()
                && self.gain_drag.is_none()
                && self.gain_edit.is_none()
            {
                layout
                    .slots
                    .iter()
                    .filter(|slot| {
                        visible(slot, layout.top, layout.bottom, w)
                            && !rack.paused(slot.id.0)
                            && !rack.bypassed(slot.id.0)
                    })
                    .find_map(|slot| {
                        [false, true]
                            .into_iter()
                            .find(|side| {
                                meter_face_hit(
                                    mouse,
                                    [wire_box_x(slot.x, *side), slot.y],
                                    (slot.id.0, *side),
                                    &self.wire_meters,
                                )
                            })
                            .map(|side| (slot.id.0, side))
                    })
                    // The `OUT` card's meter answers the double-click like
                    // any other face, whenever the card is on screen.
                    .or_else(|| {
                        (out_visible
                            && meter_face_hit(
                                mouse,
                                [out_stub, layout.flow],
                                (MASTER_WIRE_KEY, false),
                                &self.wire_meters,
                            ))
                        .then_some((MASTER_WIRE_KEY, false))
                    })
                    // And so does the `IN` card's — the capture's meter,
                    // the mirror at the rack's other end.
                    .or_else(|| {
                        let input = layout.input;
                        (visible(&input, layout.top, layout.bottom, w)
                            && meter_face_hit(
                                mouse,
                                [wire_box_x(input.x, true), layout.flow],
                                (INPUT_JACK.0, true),
                                &self.wire_meters,
                            ))
                        .then_some((INPUT_JACK.0, true))
                    })
            } else {
                None
            };
            self.meter_click.press(target, std::time::Instant::now())
        } else {
            None
        };
        if let Some((id, side)) = mode_toggle {
            self.toggle_meter_mode(rack, id, side);
        }
        // The rack's own `IN` card, standing in the first column and read
        // exactly like the `OUT` card: what the device actually delivers
        // here, rate and channel count, nothing invented. It is not a card
        // in the rack's sense — nothing is dropped on it, nothing drags off
        // it. It does carry one wire's meter: the capture as it enters the
        // rack, trimmed, measured on the stub at its right edge — the twin
        // of the master meter at the far end, and the reason the cable
        // leaving this card starts at a stub you can see. Its outgoing switch
        // cuts the feed after metering. The
        // face is where the input half of the device page is opened,
        // because the capture is the one thing about it an operator can
        // change — or the whole page, where one driver answers for both
        // directions; see [`card_page_scope`].
        let input = layout.input;
        let in_visible = visible(&input, layout.top, layout.bottom, w);
        let in_hover = in_visible
            && self.choosing.is_none()
            && hit(mouse, input.x, layout.flow, CARD_WIDTH / 2.0, TRACK_HALF);
        if in_visible {
            if let Some((fy, fhalf)) = layout.band.rect(layout.flow, 56.0) {
                ctx.rectangle(
                    input.x,
                    fy,
                    CARD_WIDTH / 2.0,
                    fhalf,
                    if in_hover {
                        style::CARD_HOVER
                    } else {
                        style::CARD
                    },
                    0.2,
                );
            }
            if layout.band.sees(layout.flow + NAME_TEXT_Y, 12.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        input.x,
                        layout.flow + NAME_TEXT_Y,
                        &self.font,
                        "IN",
                        18.0,
                        650.0,
                        style::GREEN,
                        0.2,
                    );
                });
            }
            if layout.band.sees(layout_text_y(layout.flow), 8.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        input.x,
                        layout_text_y(layout.flow),
                        &self.font,
                        format!(
                            "{} · {} ch",
                            rate_text(route.input_rate),
                            route.input.count()
                        ),
                        12.0,
                        500.0,
                        style::MUTED,
                        0.21,
                    );
                });
            }
        }
        // The trim corner at the card's right edge keeps its own clicks,
        // exactly like the `OUT` card's: without this veto, opening the
        // dB editor would also grab the face and open the device page.
        // The meter bars under the card keep theirs too — the head of the
        // chain is drawn here, amber with the rack's own pass.
        let [in_gain_x, in_gain_y] = gain_center(input.x, layout.flow, true);
        let in_timing_hover = hit(mouse, input.x, layout.flow - 58.0, CARD_WIDTH / 2.0, 9.0);
        if clicked
            && in_hover
            && self.drag.is_none()
            && !hit(mouse, in_gain_x, in_gain_y, GAIN_HALF_W, GAIN_HALF_H)
            && !in_timing_hover
        {
            self.settings_page = true;
            self.settings_scope = self.page_for(card_page_scope(PageScope::Input, cfg!(windows)));
            self.settings = None;
            // As with the cog: the page takes the whole window, so an open
            // dB editor would have no card corner left to draw in.
            self.gain_edit = None;
            self.gain_input.set_focus(false);
        }
        ctx.text(
            0.0,
            h / 2.0 - 72.0,
            &self.font,
            "Card top/bottom: split    Above/below a wire: parallel    Left/right: chain",
            14.0,
            500.0,
            style::MUTED,
            0.2,
        );
        let wire = style::WIRE;
        // One gate for the whole rack, read once a frame: every stub box on
        // every wire is measured against the same number.
        let gate = rack.meter_gate();
        // The capture meter reads the source before its outgoing switch.
        let in_stub = wire_box_x(layout.input.x, true);
        let input_key = (INPUT_JACK.0, true);
        if in_visible
            && clicked
            && mode_toggle != Some(input_key)
            && self.choosing.is_none()
            && self.drag.is_none()
            && hit(mouse, in_stub, layout.flow, STUB_HALF, STUB_TALL)
        {
            // `watch_wires` has run for this frame, so the entry is
            // there; the insert arm only keeps the click from being
            // swallowed in some state where it is not. The press block
            // owns a second click of a pair: it spent this one on the
            // mode, so the fold and the acknowledgement stand down.
            let meter = self.wire_meters.entry(input_key).or_insert_with(|| {
                let gain_db = remembered_trim(
                    rack.trim(INPUT_JACK.0, true),
                    wire_slot_key(INPUT_JACK.0, true).and_then(|key| rack.wires.gain_of(key)),
                );
                WireMeter {
                    open_circuit: false,
                    ..new_wire_meter(gain_db, rack.hot(INPUT_JACK.0, true), now())
                }
            });
            meter.open = !meter.open;
            self.acknowledge_clip(rack, MeterPos::Wire(INPUT_JACK.0, true));
        }
        if in_visible {
            wire_segment(
                ctx,
                layout.input.x + CARD_WIDTH / 2.0,
                in_stub,
                layout.flow,
                wire,
                route.input.count().clamp(1, 2),
                &[],
                layout.band,
            );
            if let Some((sy, shalf)) = layout.band.rect(layout.flow, STUB_TALL) {
                ctx.rectangle(
                    in_stub,
                    sy,
                    STUB_HALF,
                    shalf,
                    stub_color(self.wire_meters.get(&input_key), gate, wire),
                    0.25,
                );
                if rack.hot(INPUT_JACK.0, true) && stub_is_folded(&self.wire_meters, input_key) {
                    hot_outline(ctx, in_stub, sy, STUB_HALF, shalf);
                }
                if stub_is_folded(&self.wire_meters, input_key)
                    && nice_common::timing::now_ms().saturating_sub(
                        rack.last_midi_ms.load(std::sync::atomic::Ordering::Relaxed),
                    ) <= 200
                {
                    ctx.rectangle(
                        in_stub,
                        sy - shalf - 3.0,
                        STUB_HALF,
                        1.5,
                        nice_common::style::GREEN,
                        0.40,
                    );
                }
            }
            // The head of the render chain: nothing has arrived, and the
            // amber is the rack's own canvas pass — the cost every frame
            // carries before the first plugin paints, counted here once
            // and carried green by every bar downstream. Hovering opens
            // the same render line the rest of the chain wears.
            if layout.band.sees(layout.flow - 58.0, 9.0)
                && let Some(meter) = self.timing_meters.get(&INPUT_JACK)
            {
                banded(ctx, layout.band, |ctx| {
                    meter.draw(
                        ctx,
                        &self.font,
                        [input.x, layout.flow],
                        CARD_WIDTH,
                        in_timing_hover
                            && self.drag.is_none()
                            && self.choosing.is_none()
                            && self.overlay.is_none()
                            && self.gain_edit.is_none(),
                        self.ui_load.frame_ms(),
                    );
                });
            }
        }
        // The wire arrives from the rack's `IN` card's own stub. The run
        // into the `OUT` card is the master wire, whoever it last passed
        // through: its switch sits on the card's own stub, and a right-click
        // anywhere on the card, its wire or its stub mutes the output, meter
        // still reading what arrives.
        let out_hover = hit(mouse, out.x, layout.flow, CARD_WIDTH / 2.0, TRACK_HALF);
        if let Some(canvas) = &canvas {
            let master_face = broke
                && pause_target.is_none()
                && bypass_target.is_none()
                && out_visible
                && out_hover;
            if master_face {
                self.toggle_wire(rack, MASTER_WIRE_KEY, false);
            }
            canvas.paint(
                self,
                rack,
                ctx,
                flow_canvas::PaintInput {
                    mouse,
                    broke: broke
                        && !master_face
                        && pause_target.is_none()
                        && bypass_target.is_none(),
                    clicked,
                    gate,
                },
                &marks,
            );
        } else {
            let mut previous_x = wire_box_x(layout.input.x, true);
            // How wide the trunk is on the flow line as it arrives at each
            // stage. The trunk begins as wide as the device's capture, and past
            // each stage the mixer — when there is one — has folded the branches
            // down to the widest of their tails, so the trunk runs on at that
            // width. This is the same arithmetic the rack applies to the graph
            // itself when it builds one, for the same reason: nothing else
            // changes a wire's channel count.
            let mut incoming = route.input.count().clamp(1, 2);
            // The stage's own columns, worked out once for the frame: the base
            // is where its first column stands however the lanes are offset
            // within it, and its split and merge are the rings at boundary `0`
            // and boundary `width`.
            let columns = stage_columns(&groups, &layout.slots, layout.input.x);
            let input_end = columns.first().map_or(wire_box_x(out.x, false), |column| {
                column.split - if groups[0].len() > 1 { RING_CLEAR } else { 0.0 }
            });
            let input_wire_toggled = broke
                && bypass_target.is_none()
                && pause_target.is_none()
                && wire_hit(mouse, in_stub, input_end, layout.flow, in_stub);
            if input_wire_toggled {
                self.toggle_wire(rack, INPUT_JACK.0, true);
            }
            // Consume this click before the destination card inspects its lead.
            let broke = broke && !input_wire_toggled;
            let gaps = wire_gaps(&groups, &layout, |id, side| self.wire_open(rack, id, side));
            for (index, group) in groups.iter().enumerate() {
                let stage_slots = layout
                    .slots
                    .iter()
                    .filter(|slot| {
                        group
                            .iter()
                            .flat_map(|lane| lane.ids.iter())
                            .any(|id| *id == slot.id)
                    })
                    .collect::<Vec<_>>();
                // The stage's cards by lane, in the order the lanes run down: a
                // lane's head stands at the ring its span opens on, not
                // necessarily at the stage's own split.
                let stage = group
                    .iter()
                    .map(|lane| {
                        lane.ids
                            .iter()
                            .filter_map(|id| {
                                stage_slots.iter().copied().find(|slot| slot.id == *id)
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>();
                let column = columns[index];
                let base = column.base;
                let width = column.width;
                let shared = group.len() > 1;
                // Whether the wire arriving here comes out of an earlier stage rather
                // than out of the rack's `IN` jack, which decides whether the left end
                // of this stage's input is a column somebody else's wire ends in.
                let fed = index > 0;
                let split = column.split;
                // The merge column stands right of whichever lane's span reaches
                // furthest — the risers gather every lane there.
                let merge = column.merge;
                // The trunk, up to the column this stage splits at, at the height
                // signals flow at. A stage on its own sits on that very line, so its
                // trunk is the connector an operator sees running between two meters,
                // and it is that card's input: an open switch cuts a fixed gap at
                // the source meter. In a parallel stage the signals of
                // every card in it pass down into the risers it feeds, so the trunk
                // is the stage's and stays whole — like the risers themselves, which
                // are nobody's to break.
                //
                // Drawn on the flow line wherever it is, and not only where a card is
                // visible: a rack scrolled along its wiring still shows it running
                // past the edge.
                // A parallel stage's collar stands on the trunk, so the trunk
                // stops at its outer rim and starts off again at the opposite rim; the ring
                // is the crossing the wire runs through, not ink drawn over.
                let feed_to = if shared { split - RING_CLEAR } else { split };
                for (from, to, lanes) in width_runs(
                    previous_x,
                    feed_to,
                    incoming,
                    layout.flow,
                    &marks,
                    &self.mark_offsets,
                ) {
                    wire_segment(ctx, from, to, layout.flow, wire, lanes, &gaps, layout.band);
                }
                if shared {
                    // The risers, branch by branch: each one drops from the
                    // flow line into its head card carrying the width that
                    // head takes, and climbs into the merge column carrying
                    // the width its tail puts out. A branch that joins a
                    // stereo trunk down to a mono head therefore draws one
                    // riser, not two — its second conductor stays at the
                    // split column, because the join happens at that
                    // column's mixer and nowhere on the way down.
                    let row = |y: f32| y.max(layout.band.floor).min(layout.band.ceil);
                    for (branch, lane) in stage.iter().zip(group) {
                        // Every lane hands to its own rings: a lane that opens
                        // or closes mid-stage drops and climbs at the boundary
                        // its span stands on, not at the stage's outer collar.
                        let head_ring = ring_x(base, lane.start, width);
                        let tail_ring = ring_x(base, lane.end, width);
                        if let (Some(head), Some(tail)) = (branch.first(), branch.last()) {
                            // The riser starts outside the collar's air gap and
                            // never runs under the disc; a branch standing on the
                            // flow line itself has no riser to draw — its signal
                            // simply runs on through the gap beside the ring.
                            let drop = row(head.y) - layout.flow;
                            if drop.abs() > RING_CLEAR {
                                wire_riser(
                                    ctx,
                                    head_ring,
                                    layout.flow + drop.signum() * RING_CLEAR,
                                    row(head.y),
                                    wire,
                                    self.wire_lanes(rack, head.id.0, false),
                                    layout.band,
                                );
                            }
                            let climb = row(tail.y) - layout.flow;
                            if climb.abs() > RING_CLEAR {
                                wire_riser(
                                    ctx,
                                    tail_ring,
                                    row(tail.y),
                                    layout.flow + climb.signum() * RING_CLEAR,
                                    wire,
                                    self.wire_lanes(rack, tail.id.0, true),
                                    layout.band,
                                );
                            }
                        }
                    }
                }
                for (branch, lane) in stage.iter().zip(group) {
                    // The rings this lane hands off on: a full-span lane's are
                    // the stage's own split and merge; one that opens or closes
                    // mid-stage reaches only the boundary its span stands on.
                    let head_ring = ring_x(base, lane.start, width);
                    let tail_ring = ring_x(base, lane.end, width);
                    for (position, slot) in branch.iter().copied().enumerate() {
                        if !visible(slot, layout.top, layout.bottom, w) {
                            continue;
                        }
                        // Where the card stands in its branch decides the wire it owns:
                        // the head takes the ring its lane opens on, the tail feeds
                        // the ring its lane closes on, and a card in between reaches
                        // only the junctions its own chain runs through — the one the
                        // signal came from, and the one it goes on to.
                        let head = position == 0;
                        let tail = position + 1 == branch.len();
                        let x = slot.x;
                        let chain_in = junction_x(branch[position.saturating_sub(1)].x, true);
                        // A lane that opens mid-stage starts at the ring its
                        // riser foot stands under — for a full-span lane that
                        // ring is the stage's own split, and nothing moves.
                        let lead_in = if head { head_ring } else { chain_in };
                        let lead_out = if tail { tail_ring } else { junction_x(x, true) };
                        let feed_in = if head { previous_x } else { chain_in };
                        // A tail card hands its signal to the ring its lane
                        // closes on even in the last stage: from there the run
                        // into the `OUT` card is the master wire's own, cut
                        // short only by the card's switch.
                        let out_end = if !tail {
                            junction_x(x, true)
                        } else {
                            tail_ring
                        };
                        if rack.bypassed(slot.id.0) {
                            let gap = stage_slots
                                .iter()
                                .filter(|other| other.y > slot.y)
                                .map(|other| other.y - slot.y - 2.0 * TRACK_HALF)
                                .fold(24.0, f32::min);
                            let path = bypass_path(slot.x, slot.y, (gap / 2.0).min(12.0));
                            for segment in path.windows(2) {
                                banded_line(
                                    ctx,
                                    layout.band,
                                    segment[0],
                                    segment[1],
                                    nice_common::knob::AMBER,
                                    2.0,
                                    0.18,
                                );
                            }
                        }
                        for side in [false, true] {
                            let bx = wire_box_x(x, side);
                            let key = (slot.id.0, side);
                            // The whole stretch this side owns, narrowed to what a click
                            // on it may claim; see [`wire_click`]. The wire is still drawn
                            // in full, so an open one stays as easy to close as it was to
                            // open.
                            let (from, to) = wire_click(
                                x,
                                side,
                                shared && (if side { tail } else { head }),
                                fed || !head,
                                feed_in,
                                out_end,
                            );
                            if broke
                            && bypass_target.is_none()
                            && pause_target.is_none()
                            // A conversion circle standing on a wire is a
                            // left-hand handle only: the right button reads
                            // the cable beneath it, because the circle is
                            // drawn on the wire and not instead of it.
                            // A bypassed card's cables are still its cables.
                            // The dry route around the card is the engine's
                            // answer to a bypass, not the operator's to the
                            // wire: a break made here is held, stays silent
                            // while the bypass lasts, and takes effect the
                            // moment the card returns — which is exactly what
                            // the structured canvas has always done, and what
                            // the right hand's one job promises everywhere
                            // else. The stub itself belongs to bypass as
                            // before: `bypass_target` above outranks this.
                            && wire_hit(mouse, from, to, slot.y, bx)
                            {
                                // The wire as a whole is the target, not just its box:
                                // the run between two meters is long, and an operator
                                // points at it rather than at a terminal on it. Breaking
                                // is the right hand's only job, so it takes no card and
                                // starts no drag, and it leaves an expanded meter
                                // expanded — a meter that is open can still be broken.
                                self.toggle_wire(rack, slot.id.0, side);
                            }
                            if clicked
                                && mode_toggle != Some((slot.id.0, side))
                                && !rack.bypassed(slot.id.0)
                                && self.choosing.is_none()
                                && hit(mouse, bx, slot.y, STUB_HALF, STUB_TALL)
                            {
                                // Toggle. The meter has been running since the
                                // card appeared, so this only folds the track
                                // away or brings it back and the peak-hold runs
                                // straight through the collapse. The insert arm
                                // is a fallback so a click can never be
                                // swallowed, not the normal way in — but it asks
                                // the same question `watch_wires` asks, so a meter
                                // born here opens at the saved trim, on a wire
                                // remembered open, and in the mode the rack
                                // remembers for it. A press the frame's
                                // double-click block claimed for the mode never
                                // reaches this fold.
                                let meter = self.wire_meters.entry(key).or_insert_with(|| {
                                    let gain_db = remembered_trim(
                                        rack.trim(slot.id.0, side),
                                        wire_slot_key(slot.id.0, side)
                                            .and_then(|key| rack.wires.gain_of(key)),
                                    );
                                    WireMeter {
                                        open_circuit: rack.open_circuit(slot.id.0, side),
                                        ..new_wire_meter(gain_db, rack.hot(slot.id.0, side), now())
                                    }
                                });
                                meter.open = !meter.open;
                                // A click on the meter body is also the rack's
                                // "yes, I saw it": a red meter here, and every
                                // meter the clipped signal reached after it, go
                                // back to their resting colours.
                                self.acknowledge_clip(rack, MeterPos::Wire(slot.id.0, side));
                            }
                            // This card's own row: in from the column feeding its chain
                            // to the card's edge, and out from the edge to the column its
                            // chain hands off to. These are the short pieces a branch
                            // leaves to each of the cards in it; what an operator sees as
                            // one long connector between two meters is the trunk above,
                            // which runs on the flow line — the very row a solo card sits
                            // on.
                            let bypassed = rack.bypassed(slot.id.0);
                            let (inner, outer) = card_lead(x, side, lead_in, lead_out, bypassed);
                            let lanes = self.wire_lanes(rack, slot.id.0, side);
                            for (from, to, width) in
                                width_runs(inner, outer, lanes, slot.y, &marks, &self.mark_offsets)
                            {
                                wire_segment(
                                    ctx,
                                    from,
                                    to,
                                    slot.y,
                                    wire,
                                    width,
                                    &gaps,
                                    layout.band,
                                );
                            }
                            // The stub box is the whole of a minimised meter's
                            // face, so it carries everything the rack knows about
                            // the wire: red for a clip nobody has acknowledged, amber
                            // for a circuit somebody has opened, the meter's own level
                            // green for a wire carrying signal over the gate — and
                            // nothing else brightens it — and the plain wire colour
                            // while nothing is passing.
                            let stub_color = stub_color(self.wire_meters.get(&key), gate, wire);
                            if let Some((sy, shalf)) = layout.band.rect(slot.y, STUB_TALL) {
                                ctx.rectangle(bx, sy, STUB_HALF, shalf, stub_color, 0.25);
                                if rack.hot(slot.id.0, side)
                                    && stub_is_folded(&self.wire_meters, key)
                                {
                                    hot_outline(ctx, bx, sy, STUB_HALF, shalf);
                                }
                                let midi_ms = if side {
                                    rack.last_midi_ms.load(std::sync::atomic::Ordering::Relaxed)
                                } else {
                                    rack.node_midi_ms(slot.id.0)
                                };
                                if stub_is_folded(&self.wire_meters, key)
                                    && nice_common::timing::now_ms().saturating_sub(midi_ms) <= 200
                                {
                                    ctx.rectangle(
                                        bx,
                                        sy - shalf - 3.0,
                                        STUB_HALF,
                                        1.5,
                                        nice_common::style::GREEN,
                                        0.40,
                                    );
                                }
                            }
                        }
                    }
                }
                // Out of this stage the trunk carries whatever the join hands
                // on: a single chain keeps its tail's width, and a parallel
                // stage leaves on the mixer, which folds the branches to the
                // widest of their tails — the same width the rack builds its
                // graph at.
                incoming = stage
                    .iter()
                    .filter_map(|branch| branch.last())
                    .map(|tail| self.wire_lanes(rack, tail.id.0, true))
                    .max()
                    .unwrap_or_else(|| route.output.count().clamp(1, 2));
                // The next trunk hands over to the ring too: it starts where
                // the collar's clearance ends, so no wire crosses the rim on
                // its way out of a shared stage.
                previous_x = if shared { merge + RING_CLEAR } else { merge };
            }
            // The master wire, drawn past the loop so it keeps running when
            // the card it feeds has scrolled away. It ends at the `OUT`
            // card's edge and its switch sits on the card's own stub: a
            // right-click on the card's face, on the wire, or on the stub
            // mutes the output, and the meter keeps reading what arrives
            // while the circuit is open.
            let (mfrom, mto) = wire_click(
                out.x,
                false,
                false,
                !groups.is_empty(),
                previous_x,
                out.x - CARD_WIDTH / 2.0,
            );
            let out_hover = hit(mouse, out.x, layout.flow, CARD_WIDTH / 2.0, TRACK_HALF);
            if broke
            && bypass_target.is_none()
            && pause_target.is_none()
            // As with a card's own wires: a circle on the master wire is
            // a mark the left hand can slide, and the right button cuts
            // the wire it stands on like any other.
            && ((out_visible && out_hover) || wire_hit(mouse, mfrom, mto, layout.flow, out_stub))
            {
                self.toggle_wire(rack, MASTER_WIRE_KEY, false);
            }
            let out_head = out.x - CARD_WIDTH / 2.0;
            for (from, to, lanes) in width_runs(
                previous_x,
                out_head,
                // The master wire is what the rack hands the device, so it runs
                // as wide as the playback side is: the engine refuses a graph
                // whose tail is any other width, map aside. A conversion
                // standing on the wire steps it down or up at its circle
                // regardless — the mark's own widths say what each side carries.
                route.output.count().clamp(1, 2),
                layout.flow,
                &marks,
                &self.mark_offsets,
            ) {
                wire_segment(ctx, from, to, layout.flow, wire, lanes, &gaps, layout.band);
            }
        }
        // The conversions themselves, drawn last among the wires so a circle
        // always reads as the thing standing on a wire and never as a wire
        // passing under it. The ring is the collar the mixer's join already
        // uses for the same reason — a crossing is hard to see against the
        // strokes it cuts — and the pins are the proof of what it does: as
        // many strokes as the wire carries, on the side it carries them on,
        // pointing with the signal. The count is read off the compiled graph,
        // so the number of pins can only ever be the number the engine wired.
        for mark in &marks {
            let [x, y] = mark.centre(&self.mark_offsets);
            let color = if hit(mouse, x, y, MARK_HIT, MARK_HIT) {
                MARK_HOVER
            } else {
                wire
            };
            if layout.band.sees(y, MARK_RADIUS + 2.0) {
                banded(ctx, layout.band, |ctx| {
                    // The disc cannot be answered to the band as a box can,
                    // so it takes the glass' own shear: the canvas clip cuts
                    // its pixels at the band's edge, and only a disc the band
                    // hides wholly leaves the frame - `sees` keeps the click
                    // and the drawing saying the same thing.
                    ctx.circle(x, y, MARK_RADIUS, color, 0.15);
                    ctx.circle(x, y, MARK_RADIUS - 2.0, style::BACKDROP, 0.16);
                    // The pins start just inside the ring and run past it, onto the
                    // wire they count, so a pin and the lane it belongs to meet.
                    for (pins, ahead) in
                        [(mark.inputs, -mark.forward), (mark.outputs, mark.forward)]
                    {
                        let (root, tip) = (4.0 * ahead, (MARK_RADIUS + 2.0) * ahead);
                        for lane in 0..pins.clamp(1, 2) {
                            let offset = lane_offset(lane, pins);
                            if mark.vertical {
                                if let Some((lo, hi)) = layout.band.span(y + root, y + tip) {
                                    ctx.line(x + offset, lo, x + offset, hi, color, 1.8, 0.22);
                                }
                            } else if let Some((cy, chalf)) = layout.band.rect(y + offset, 0.9) {
                                ctx.rectangle(
                                    x + (root + tip) / 2.0,
                                    cy,
                                    (tip - root).abs() / 2.0,
                                    chalf,
                                    color,
                                    0.22,
                                );
                            }
                        }
                    }
                });
            }
        }
        // The `OUT` card's face is also its way into the device page: a
        // left-click opens the playback half of it, exactly as the `IN`
        // card opens the capture half — and on a platform where one driver
        // carries both directions, both cards open the whole of it, as
        // [`card_page_scope`] says. The two corners of the face keep
        // their own clicks — the trim at its input corner and the budget
        // bar along its top — and the stub beside it is a switch, so the
        // face answers only where nothing else on it reaches.
        let [out_gain_x, out_gain_y] = gain_center(out.x, layout.flow, false);
        if clicked
            && out_visible
            && out_hover
            && self.drag.is_none()
            && self.choosing.is_none()
            && !hit(mouse, out_gain_x, out_gain_y, GAIN_HALF_W, GAIN_HALF_H)
            && !hit(mouse, out.x, layout.flow - 58.0, CARD_WIDTH / 2.0, 9.0)
        {
            self.settings_page = true;
            self.settings_scope = self.page_for(card_page_scope(PageScope::Output, cfg!(windows)));
            self.settings = None;
            self.gain_edit = None;
            self.gain_input.set_focus(false);
        }
        // The `OUT` card's face: nothing is ever dropped on it, dragged
        // off it or deleted from it — the face is where the trim corner
        // lives and where a right-click finds the mute switch.
        if out_visible {
            if let Some((fy, fhalf)) = layout.band.rect(layout.flow, 56.0) {
                ctx.rectangle(
                    out.x,
                    fy,
                    CARD_WIDTH / 2.0,
                    fhalf,
                    if out_hover {
                        style::CARD_HOVER
                    } else {
                        style::CARD
                    },
                    0.2,
                );
            }
            if layout.band.sees(layout.flow + NAME_TEXT_Y, 12.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        out.x,
                        layout.flow + NAME_TEXT_Y,
                        &self.font,
                        "OUT",
                        18.0,
                        650.0,
                        style::GREEN,
                        0.2,
                    );
                });
            }
            if layout.band.sees(layout_text_y(layout.flow), 8.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        out.x,
                        layout_text_y(layout.flow),
                        &self.font,
                        match self
                            .timing_meters
                            .get(&NodeId(MASTER_WIRE_KEY))
                            .and_then(TimingMeter::reading)
                        {
                            Some(total) => format!(
                                "{} · {} ch · {:.1}%",
                                rate_text(route.output_rate),
                                route.output.count(),
                                total * 100.0
                            ),
                            None => format!(
                                "{} · {} ch",
                                rate_text(route.output_rate),
                                route.output.count()
                            ),
                        },
                        12.0,
                        500.0,
                        style::MUTED,
                        0.21,
                    );
                });
            }
            // The rack's whole audio budget, drawn exactly like a card's
            // own bar: purple is spent before the last card ran, green
            // is that card, and hovering opens the same budget tooltip.
            let out_timing_hover = hit(mouse, out.x, layout.flow - 58.0, CARD_WIDTH / 2.0, 9.0);
            if layout.band.sees(layout.flow - 58.0, 9.0)
                && let Some(meter) = self.timing_meters.get(&NodeId(MASTER_WIRE_KEY))
            {
                banded(ctx, layout.band, |ctx| {
                    meter.draw(
                        ctx,
                        &self.font,
                        [out.x, layout.flow],
                        CARD_WIDTH,
                        out_timing_hover
                            && self.drag.is_none()
                            && self.choosing.is_none()
                            && self.overlay.is_none()
                            && self.gain_edit.is_none(),
                        self.ui_load.frame_ms(),
                    );
                });
            }
        }
        // The master output's stub, folded and unfolded by a click
        // exactly like a card's, and the trim in the card's input corner.
        // It meters what leaves the rack — every branch summed, then
        // trimmed — and it carries a switch like any card's stub: the
        // right hand mutes the output above, and the meter keeps reading
        // what arrives while the circuit is open.
        let master_key = (MASTER_WIRE_KEY, false);
        if clicked
            && mode_toggle != Some(master_key)
            && self.choosing.is_none()
            && hit(mouse, out_stub, layout.flow, STUB_HALF, STUB_TALL)
        {
            // `watch_wires` has run for this frame, so the entry is
            // there; the insert arm only keeps the click from being
            // swallowed in some state where it is not.
            let meter = self.wire_meters.entry(master_key).or_insert_with(|| {
                let gain_db = remembered_trim(
                    rack.trim(MASTER_WIRE_KEY, false),
                    rack.wires.gain_of(MASTER_WIRE_KEY),
                );
                WireMeter {
                    open_circuit: false,
                    ..new_wire_meter(gain_db, rack.hot(MASTER_WIRE_KEY, false), now())
                }
            });
            meter.open = !meter.open;
            self.acknowledge_clip(rack, MeterPos::Wire(MASTER_WIRE_KEY, false));
        }
        if let Some((sy, shalf)) = layout.band.rect(layout.flow, STUB_TALL) {
            ctx.rectangle(
                out_stub,
                sy,
                STUB_HALF,
                shalf,
                stub_color(self.wire_meters.get(&master_key), gate, wire),
                0.25,
            );
            if rack.hot(MASTER_WIRE_KEY, false) && stub_is_folded(&self.wire_meters, master_key) {
                hot_outline(ctx, out_stub, sy, STUB_HALF, shalf);
            }
            if stub_is_folded(&self.wire_meters, master_key)
                && nice_common::timing::now_ms()
                    .saturating_sub(rack.last_midi_ms.load(std::sync::atomic::Ordering::Relaxed))
                    <= 200
            {
                ctx.rectangle(
                    out_stub,
                    sy - shalf - 3.0,
                    STUB_HALF,
                    1.5,
                    nice_common::style::GREEN,
                    0.40,
                );
            }
        }
        // A press on a corner readout belongs to that readout: it
        // stands inside its card's hover rect, so without this veto the
        // opening click would also grab the card and start a drag. The
        // readout's rect stands on every card the rack draws — entry or
        // not, expanded or collapsed, corner drawn or blanked at unity —
        // so the veto is the rect alone, and the number is never a way
        // to move a card.
        let readout_press = press
            && self.overlay.is_none()
            && self.gain_edit.is_none()
            && self.choosing.is_none()
            && self.gain_drag.is_none()
            && layout.slots.iter().any(|slot| {
                visible(slot, layout.top, layout.bottom, w)
                    && !rack.bypassed(slot.id.0)
                    && !rack.paused(slot.id.0)
                    && [false, true].into_iter().any(|side| {
                        let [gx, gy] = gain_center(slot.x, slot.y, side);
                        hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
                    })
            });
        let mut remove = None;
        for slot in &layout.slots {
            if !visible(slot, layout.top, layout.bottom, w) {
                continue;
            }
            let card = rack.cards.iter().find(|card| card.id == slot.id).unwrap();
            let x = slot.x;
            let y = slot.y;
            let hover = hit(mouse, x, y, CARD_WIDTH / 2.0, 56.0);
            let paused = rack.paused(card.id.0);
            // The card answers the band like everything else on the canvas:
            // a card half off the foot is drawn to its edge and no further,
            // and the words on it stand or fall by whether their own line
            // fits the glass.
            if let Some((fy, fhalf)) = layout.band.rect(y, 56.0) {
                ctx.rectangle(
                    x,
                    fy,
                    CARD_WIDTH / 2.0,
                    fhalf,
                    if paused {
                        style::CARD_PAUSED
                    } else if self.drag == Some(card.id) {
                        style::CARD_DRAG
                    } else if hover {
                        style::CARD_HOVER
                    } else {
                        style::CARD
                    },
                    0.2,
                );
            }
            if layout.band.sees(y + NAME_TEXT_Y, 12.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        x,
                        y + NAME_TEXT_Y,
                        &self.font,
                        short(&card.name, 16),
                        18.0,
                        600.0,
                        if paused {
                            nice_common::knob::MUTED
                        } else {
                            style::TEXT
                        },
                        0.21,
                    );
                });
            }
            if layout.band.sees(layout_text_y(y), 8.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        x,
                        layout_text_y(y),
                        &self.font,
                        if paused {
                            "PAUSED".into()
                        } else {
                            format!("{} → {}", card.inputs, card.outputs)
                        },
                        12.0,
                        500.0,
                        style::MUTED,
                        0.21,
                    );
                });
            }
            let timing_hover = hit(mouse, x, y - 58.0, CARD_WIDTH / 2.0, 9.0);
            if layout.band.sees(y - 58.0, 9.0)
                && let Some(meter) = self.timing_meters.get(&card.id)
            {
                banded(ctx, layout.band, |ctx| {
                    meter.draw(
                        ctx,
                        &self.font,
                        [x, y],
                        CARD_WIDTH,
                        timing_hover
                            && self.drag.is_none()
                            && self.choosing.is_none()
                            && self.overlay.is_none()
                            && self.gain_edit.is_none(),
                        frame_ms,
                    );
                });
            }
            let rx = x + CARD_WIDTH / 2.0 - 14.0;
            let ry = y + 42.0;
            if layout.band.sees(ry, 12.0) {
                banded(ctx, layout.band, |ctx| {
                    ctx.text(
                        rx,
                        ry,
                        &self.font,
                        "×",
                        18.0,
                        600.0,
                        style::DELETE_INK,
                        0.22,
                    );
                });
            }
            if !rack.busy() && self.choosing.is_none() && !readout_press {
                if clicked && hit(mouse, rx, ry, 12.0, 12.0) {
                    remove = Some(card.id);
                } else if clicked && hover {
                    self.drag = Some(card.id);
                    self.press_origin = mouse;
                    self.moved = false;
                }
            }
            // The hover tooltip draws far above the rack, where an open
            // corner field would sit, so it stands aside while the
            // editor is up.
            if hover
                && !timing_hover
                && self.drag.is_none()
                && self.choosing.is_none()
                && self.overlay.is_none()
                && self.gain_edit.is_none()
            {
                draw_details(ctx, &self.font, card);
            }
        }
        if rack.cards.is_empty() {
            ctx.text(
                0.0,
                layout.flow - 90.0,
                &self.font,
                "Drop a CLAP file here",
                23.0,
                550.0,
                style::CAPTION,
                0.2,
            );
        }
        if let Some(id) = remove {
            // A card that leaves the rack leaves the lens with it: the
            // ward holds an id the walk will never ask about again, but
            // the page would go on naming a card that is gone.
            if rack.surg.target() == Some(id) {
                rack.surg_disarm();
            }
            let cards = rack
                .cards
                .iter()
                .filter(|card| card.id != id)
                .cloned()
                .collect();
            // The same question a drop asks, because taking a card out of a
            // chain can put its two neighbours on the wrong widths for each
            // other — which the rack answers by seating what the operator asked
            // for and saying where it had to fold, rather than reporting a rack
            // that cannot lose a card.
            self.seat(rack, cards);
            self.drag = None;
        }
        // Cancellation wins over a release delivered in the same frame.
        if ctx.key_down(frost::KeyCode::Escape) {
            self.drag = None;
            self.press_origin = None;
        }
        if self.drag.is_some()
            && let (Some(a), Some(b)) = (self.press_origin, mouse)
        {
            self.moved |= (a[0] - b[0]).hypot(a[1] - b[1]) > 5.0;
        }
        if released
            && !self.moved
            && let Some(id) = self.drag.take()
        {
            if self.surg_aim {
                // The ward's aim outranks the editor's window: a click
                // spent aiming the lens is not also a click opening a
                // plugin. A refused aim (no transport, a card gone) keeps
                // the latch lit — the next card may still answer — and
                // says why in the status line.
                match rack.surg_arm(id, self.surg_draft) {
                    Ok(()) => {
                        self.surg_aim = false;
                        self.surg_page = true;
                        let name = rack
                            .cards
                            .iter()
                            .find(|card| card.id == id)
                            .map_or_else(|| "the card".to_string(), |card| card.name.clone());
                        rack.message = format!("the ward reads {name}");
                    }
                    Err(why) => rack.message = why,
                }
            } else if rack
                .session
                .as_mut()
                .is_some_and(|s| s.editor_supported(id))
            {
                if self.hosted {
                    if !self.open_card_window(rack, id, ctx.scale_factor()) {
                        // No window to open — a plugin that refuses the
                        // embed, a platform whose frame doors are not built —
                        // so the click answers itself the way a hosted click
                        // always used to: the parameter overlay, drawn here
                        // on the canvas this rack does own, the sentence
                        // saying what stands in for what.
                        self.refuse_card_window(rack, id, None);
                    }
                } else {
                    self.windows.open(id);
                }
            } else {
                self.overlay = Some(id);
                self.parameter_scroll = 0.0;
            }
        }
        let preview_mouse = if self.external_drag {
            native_mouse
        } else {
            mouse
        };
        if (self.drag.is_some() && self.moved) || self.external_drag {
            let joins = canvas
                .as_ref()
                .map(|c| c.fork_targets(self.drag))
                .unwrap_or_else(|| fork_marks(&groups, &layout.slots, layout.flow, self.drag));
            let jacks = hands_out(&rack.cards, rack.route().input);
            let runs = canvas
                .as_ref()
                .map(|c| c.run_targets(self.drag))
                .unwrap_or_else(|| wire_runs(&groups, &layout, self.drag, &jacks));
            let target = target_at(
                preview_mouse,
                &layout.slots,
                self.drag,
                &DropZones {
                    joins: &joins,
                    runs: &runs,
                },
                layout.top,
                layout.bottom,
                w,
            );
            let target = self.canonical_drop(rack, target, self.drag);
            if let Some(target) = target {
                // A drop can be aimed at a rack end as well as at a card,
                // and the ends stand outside `slots`: that is where the
                // first plugin of an empty rack lands.
                let slot = layout
                    .slots
                    .iter()
                    .find(|slot| slot.id == target.card)
                    .unwrap_or(if target.card == INPUT_JACK {
                        &layout.input
                    } else {
                        &layout.output
                    });
                let parallel = matches!(target.side, Side::Above | Side::Below);
                // A serial landing beside a conversion circle belongs to one
                // *side* of it, and the two sides hand over wires of
                // different widths — on an empty rack's wire or on any wire
                // of a populated chain: the bar stands in the half that was
                // aimed at, and the width it promises is said out loud, since
                // it is the one thing the pick will be held to. Every other
                // serial landing is the middle of its run.
                let aimed = match target.side {
                    Side::Left | Side::Right => {
                        chain_split(&target, preview_mouse, &runs, &marks, &self.mark_offsets)
                    }
                    _ => None,
                };
                let want = aimed.map(|(want, _)| format!("Chain, {want} in"));
                // Mirrors `place`: a ring drop belongs to the whole fork,
                // so its tick spans every lane; any other drop belongs to
                // the hovered lane, at the position it was aimed at.
                match target.side {
                    Side::Split | Side::Join => {
                        if let Some(mark) = joins.iter().find(|mark| {
                            mark.scope == target.scope
                                && mark.anchor == target.card
                                && mark.side == target.side
                        }) {
                            let [x, y] = fork_drop_point(mark);
                            ctx.rectangle(x, y, 2.0, 70.0, style::GREEN, 0.5);
                        }
                    }
                    Side::Left | Side::Right => {
                        let [x, y] = aimed
                            .map(|(_, at)| at)
                            .unwrap_or_else(|| serial_drop_point(&target, slot, &runs));
                        ctx.rectangle(x, y, 2.0, 70.0, style::GREEN, 0.5);
                    }
                    Side::Above | Side::Below => {
                        let [x, y] = parallel_drop_point(
                            &target,
                            slot,
                            &layout.slots,
                            self.drop_cache.as_ref().map(|cache| &cache.targets),
                        );
                        ctx.rectangle(x, y, 130.0, 2.0, style::GREEN, 0.5);
                    }
                }
                if let Some([x, y]) = preview_mouse {
                    ctx.text(
                        x,
                        y + 30.0,
                        &self.font,
                        match target.side {
                            Side::Split => "Ahead of the split",
                            Side::Join => "After the merge",
                            Side::Above | Side::Below => "Split around the card",
                            _ if parallel => "Parallel branch",
                            _ => want.as_deref().unwrap_or("Chain"),
                        },
                        15.0,
                        550.0,
                        style::GREEN,
                        0.6,
                    );
                }
                if released && let Some(id) = self.drag {
                    // A card the rack already owns is asked the very question a
                    // visiting one is asked: the aim above named the wire this
                    // drop lands on and what that wire carries, so the card is
                    // put on that width before the engine is asked to wire it.
                    // A door that knows both buses walks out of a mono lane and
                    // onto the stereo pair and wears the pair; one that knows
                    // only the bus it came with stays where it stands, answered
                    // by the engine's own refusal rather than by a rule of thumb.
                    let mut cards = rack.cards.clone();
                    if let Some((width, _)) = aimed
                        && let Some(moving) = cards.iter_mut().find(|card| card.id == id)
                    {
                        moving.take_width(width);
                    }
                    match crate::runtime::arrange(cards, id, target) {
                        Ok(cards) => self.seat(rack, cards),
                        Err(error) => rack.message = error,
                    }
                    self.drag = None;
                }
            } else if released || mouse.is_none() {
                self.drag = None;
            }
            if ctx.key_down(frost::KeyCode::Escape) {
                self.drag = None;
            }
        }
        let time = now();
        let input = f32::from_bits(rack.levels.input.load(Ordering::Relaxed));
        let output = f32::from_bits(rack.levels.output.load(Ordering::Relaxed));
        let fresh = time.saturating_sub(rack.levels.updated.load(Ordering::Acquire)) < 250;
        let db = |sample: f32| {
            if fresh && sample > 1e-7 {
                20.0 * sample.log10()
            } else {
                -120.0
            }
        };
        let input_peak = f32::from_bits(rack.levels.input_peak.load(Ordering::Relaxed));
        let output_peak = f32::from_bits(rack.levels.output_peak.load(Ordering::Relaxed));
        self.input.tick(db(input), db(input_peak), time);
        self.output.tick(db(output), db(output_peak), time);
        // Dragging an open meter with the left button trims its gain
        // *relative* to where the trim stands: each frame's pointer step
        // nudges the gain by a step-scaled amount, so a slow drag keeps
        // fractions-of-a-dB control while a fast flick sweeps the range
        // (see gain_drag_delta). The grab tracks the pointer itself, so
        // the drag survives the card scrolling out of view, and it lets
        // go the moment the button, an editor overlay or Escape takes
        // the pointer away.
        if let Some((id, side, last_y)) = self.gain_drag {
            if ctx.key_down(frost::KeyCode::Escape) || !down || self.overlay.is_some() {
                self.gain_drag = None;
            } else if let Some([_, my]) = ctx.mouse_position()
                && let Some(db) = self
                    .wire_meters
                    .get(&(id, side))
                    .map(|wire| gain_drag_delta(my - last_y, wire.gain_db))
            {
                self.set_trim(rack, id, side, db);
                self.gain_drag = Some((id, side, my));
            } else {
                self.gain_drag = None;
            }
        }
        // The dB editor stands until it is answered: Escape abandons the
        // draft, an editor whose card vanished — deleted, or scrolled out of
        // the layout, or an overlay taking the window — dies with it, and a
        // press outside the field commits the draft if it parses and drops it
        // otherwise. Testing "outside" needs the field's live rect, so its
        // card is looked up again here; a card scrolled off-screen has no
        // rect, which makes any press an outside one. (Enter is answered
        // where the field itself draws, in the meter loop.) The field's
        // survival never depended on the meter being open, or on there being
        // a meter: the readout is on the card, so the card is what the field
        // belongs to — and for the master output, on the `OUT` card's
        // input corner, a card that is never gone and only ever moves
        // with the layout.
        if let Some((id, side)) = self.gain_edit {
            let master = id == MASTER_WIRE_KEY;
            // The `IN` jack's corner is the same story as the master's:
            // no card is keyed `0`, so the card never goes — the field
            // belongs to a fixed corner of the canvas.
            let input_jack = !master && id == INPUT_JACK.0 && side;
            let gone = !master && !input_jack && !layout.slots.iter().any(|slot| slot.id.0 == id);
            if ctx.key_down(frost::KeyCode::Escape) || self.overlay.is_some() || gone {
                self.gain_edit = None;
                self.gain_input.set_focus(false);
            } else if press {
                let inside = if master {
                    let [gx, gy] = gain_center(out.x, layout.flow, false);
                    out_visible && hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
                } else if input_jack {
                    let input = layout.input;
                    let [gx, gy] = gain_center(input.x, layout.flow, true);
                    visible(&input, layout.top, layout.bottom, w)
                        && hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
                } else {
                    layout
                        .slots
                        .iter()
                        .find(|slot| slot.id.0 == id && visible(slot, layout.top, layout.bottom, w))
                        .is_some_and(|slot| {
                            let [gx, gy] = gain_center(slot.x, slot.y, side);
                            hit(mouse, gx, gy, GAIN_HALF_W, GAIN_HALF_H)
                        })
                };
                if !inside {
                    let draft = self.gain_input.buffer().to_string();
                    if let Some(db) = parse_gain(&draft) {
                        self.set_trim(rack, id, side, db);
                    }
                    self.gain_edit = None;
                    self.gain_input.set_focus(false);
                }
            }
        }
        for ((id, side), wire) in &mut self.wire_meters {
            // A wire whose card was removed — and there is no card behind
            // the master jack's phantom input side, which `watch_wires`
            // never gives an entry either way — samples as gone, so its
            // meter decays to silence on its own. Nothing prunes the entry,
            // and nothing draws it either: its id is never handed out again.
            let key = wire_slot_key(*id, *side);
            // This loop only listens. Re-stating trims and switches used to ride
            // every frame it drew, because a wire registered while audio was
            // stopped comes up at unity and something had to re-claim it. The
            // rack does that at the build now — the same promise, and one a rack
            // with no window can keep too.
            // The engine publishes both meter lanes for every wire; a
            // mono wire simply publishes silence on its second, and a
            // wider one has already been folded into two lanes by the
            // engine, so two ticks per wire is all the rack ever does.
            let lanes = key
                .and_then(|key| rack.wires.sample_lanes(key))
                .unwrap_or_default();
            if *side && rack.paused(*id) && !rack.bypassed(*id) {
                wire.restart(time);
            } else {
                for (lane, meter) in wire.peaks.iter_mut().enumerate() {
                    meter.tick(db(lanes.rms[lane]), db(lanes.peak[lane]), time);
                }
            }
        }
        for slot in &layout.slots {
            if rack.bypassed(slot.id.0) || !visible(slot, layout.top, layout.bottom, w) {
                continue;
            }
            for side in [false, true] {
                // The readout stands on every card the rack draws and is
                // drawn by the rack alone: entry or not, expanded or
                // collapsed, and whatever plugin the card happens to hold.
                let paused = rack.paused(slot.id.0);
                self.paint_wire_meter(
                    rack,
                    ctx,
                    dt,
                    mouse,
                    down,
                    clicked,
                    gain_reset,
                    mode_toggle,
                    slot.id.0,
                    side,
                    [wire_box_x(slot.x, side), slot.y],
                    gain_center(slot.x, slot.y, side),
                    paused,
                    layout.band,
                );
            }
        }
        // The `OUT` card carries the same meter for the summed signal, at
        // the same handles and with the same gestures; it is drawn
        // whenever its card is, never paused, and holds the mute switch
        // on its stub.
        if out_visible {
            self.paint_wire_meter(
                rack,
                ctx,
                dt,
                mouse,
                down,
                clicked,
                gain_reset,
                mode_toggle,
                MASTER_WIRE_KEY,
                false,
                [out_stub, layout.flow],
                gain_center(out.x, layout.flow, false),
                false,
                layout.band,
            );
        }
        // The `IN` card carries its twin for the capture entering the
        // rack — same meter, same trim gestures, no switch behind it.
        if in_visible {
            self.paint_wire_meter(
                rack,
                ctx,
                dt,
                mouse,
                down,
                clicked,
                gain_reset,
                mode_toggle,
                INPUT_JACK.0,
                true,
                [in_stub, layout.flow],
                gain_center(layout.input.x, layout.flow, true),
                false,
                layout.band,
            );
        }
        let fit = (w / 1000.0).clamp(0.45, 1.0);
        // The master pair rides the family's foot like every panel's
        // meters: the bar at twenty-eight of fit above the edge, the
        // house numerals under it. The parameter overlay's message keeps
        // its own bottom line — its scrim hides these rails while it
        // speaks, so the two never share the row.
        let y = -h / 2.0 + 28.0 * fit;
        // The words that name the rails ride the rails' own line, measured
        // from the borders inward the way nice-echo lays its meter row out:
        // `IN` outside the input rail, `OUT` outside the output's. Each rail
        // is anchored at the border it reads from, and every pixel the
        // window gains stands in the space between them.
        let in_word = "IN";
        let out_word = "OUT";
        let in_w = ctx.text_width(&self.font, in_word, 13.0, 550.0);
        let out_w = ctx.text_width(&self.font, out_word, 13.0, 550.0);
        let (in_x, out_x, half) = master_rails(w, fit, in_w, out_w);
        let over_input = self.input.draw(
            ctx,
            &self.font,
            [in_x, y],
            half,
            fit,
            nice_common::meter::INCOMING,
        );
        let over_output = self.output.draw(
            ctx,
            &self.font,
            [out_x, y],
            half,
            fit,
            nice_common::meter::OUTGOING,
        );
        // The two master meters take part in the same acknowledgement rule as
        // the wire meters: the input one is upstream of every card, so
        // acknowledging it clears the rack end to end, and the output one is
        // last, so it clears nothing but itself.
        if clicked && over_input {
            self.acknowledge_clip(rack, MeterPos::MasterIn);
        }
        if clicked && over_output {
            self.acknowledge_clip(rack, MeterPos::MasterOut);
        }
        ctx.text(
            -w / 2.0 + METER_WORD_EDGE + in_w / 2.0,
            y,
            &self.font,
            in_word,
            13.0,
            550.0,
            style::LIVE,
            0.2,
        );
        ctx.text(
            w / 2.0 - METER_WORD_EDGE - out_w / 2.0,
            y,
            &self.font,
            out_word,
            13.0,
            550.0,
            style::LIVE,
            0.2,
        );
        // What the rack has to say about itself is drawn nowhere here. The
        // words are the caption's — the preset, the star, the last fact —
        // and this rack's own pass already speaks them: in the title bar for
        // a standalone rack, on the canvas under the icon group for a hosted
        // one (see `hosted`). This file used to draw the runtime's message
        // here as well, in three amber lines at the foot, and a player who
        // read both mouths got the same fact twice, once in each tense: the
        // title bar's copy had a four second clock and this one did not. One
        // sentence, said once.
        if self.choosing.is_some() {
            let choices = self.choosing.as_ref().unwrap();
            let items = choices
                .descriptors
                .iter()
                .map(|descriptor| (descriptor.name.clone(), descriptor.id.clone()))
                .collect::<Vec<_>>();
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                1.0,
                nice_common::dropdown::Placement::Centred([200.0, 14.0]),
                0.8,
                clicked,
                &items,
                0,
                "",
                "SELECT PLUGIN",
                false,
                &mut self.dropdown_scroll,
                &mut self.dropdown_drag,
            );
            if let Some(index) = response.picked {
                let choosing = self.choosing.take().unwrap();
                self.add(rack, choosing, index);
            } else if ctx.key_down(frost::KeyCode::Escape) || (clicked && !response.consumed) {
                self.choosing = None;
            }
        }
        if let Some(id) = self.overlay {
            self.draw_parameters(rack, ctx, id, overlay_clicked, down);
        }
        // A card's editor window is a window, not a drawing, and this is the
        // hosted rack's steady beat — the one place its frames are kept
        // true: the plugin's news about its view followed, a resized frame
        // settled against the shape the plugin agrees to, windows the
        // operator closed at their title bar taken down through the host,
        // renames carried into title bars, and resting rectangles remembered.
        // (For the standalone this map is empty and the call is nothing: its
        // editors live in `windows` and the winit loop, as they always did.)
        // On X11 this beat is also where standing asks come back: a frame the
        // editor loop could not make, or a plugin that refused the embed, is
        // refused *here* rather than at the click, and the card gets the
        // canvas's own fallback — the same overlay and sentence an instant
        // refusal earns on every other platform.
        for (id, why) in self.frames.service(rack, ctx.scale_factor()) {
            self.refuse_card_window(rack, id, Some(&why));
        }
        // The rack's own pass, timed from just after the pokes to the last
        // drawn command here — the cost the `IN` card wears in amber as
        // the frame's starting one, and which every bar downstream then
        // carries in green, counted once. The present still follows this
        // call (frost's, after `process` returns) and is the one part of a
        // frame no in-process clock can price: a GPU or display that
        // outlasts every share here shows up as missed retraces in the
        // `Late@` row of the OUT card's tooltip. Fed after the draw, read
        // by next frame's head bar.
        // The preset icons and whatever dropdown stands behind them draw
        // last, above the whole rack: a popup that loses a click to a card
        // is a card moved by accident, and the name field is a popup too.
        // The panel's half of the family's flow: it feeds the saver what is
        // current, and what the file holds when a list is open — the whole
        // rack serialised is the rack's picture, its roster, its routing,
        // its byte-states and its gains, every one of them part of the
        // document. Only a flow in progress needs it written out; a frame
        // that draws no dropdown has no use for a serialised rack.
        // The hosted rack's mouth: no title bar of its own, so the very
        // sentence the title bar carries is drawn here instead, under the
        // toolbar's icon group and right-aligned to the cog that anchors it
        // — the group's own readout, amber while a fact stands and quietly
        // inked before the rack has said anything. One line, scaled to fit
        // rather than cut, the way the frame's load label is; and drawn
        // before the saver's chrome, so a dropdown outranks it like
        // everything else.
        if self.hosted {
            let words = status_line(
                worn.as_deref(),
                self.history.can_undo(),
                Self::said(rack),
                self.xruns,
            );
            let asked = 14.0;
            let measured = ctx.text_width(&self.font, &words, asked, 500.0);
            let band = (w - 24.0).max(40.0);
            let (ink, wide) = if measured > band {
                (asked * band / measured, band)
            } else {
                (asked, measured)
            };
            ctx.text(
                gx + 9.0 - wide / 2.0,
                gy - 26.0,
                &self.font,
                &words,
                ink,
                500.0,
                if Self::said(rack).is_some() {
                    style::AMBER
                } else {
                    style::LIVE
                },
                0.2,
            );
        }
        // Whether a flow stood when the frame began: the Enter that commits
        // a typed name closes its flow mid-frame, and a comparison must not
        // read that same Enter as a settle — one press, one decision.
        let popup_was_open = self.saver.active();
        self.saver.remember(rack.preset_name.clone());
        let document = if self.saver.active() {
            rack.document_text()
        } else {
            String::new()
        };
        let outcome = self.saver.chrome(
            ctx,
            &self.font,
            &self.icons,
            [w, h],
            fit,
            &arrows,
            self.history.can_undo(),
            self.save_hot,
            self.load_hot,
            press,
            dt,
            move || nice_common::presets::Payload::Text(document),
        );
        match outcome {
            Some(nice_common::presets::Outcome::Saved { name }) => {
                // The contract, discharged by the rack: the picture is kept,
                // and the road to it is behind the player — the stack clears
                // and the name arrives together, the two halves of "this is
                // the picture now", and they move as one or not at all. A
                // save needs no chain: it kept what was already running.
                rack.preset_name = Some(name.clone());
                self.history = Default::default();
                let news = format!("Saved preset {name}");
                rack.message = news;
            }
            Some(nice_common::presets::Outcome::Loaded { name, payload }) => {
                self.wear_preset(rack, name, payload);
            }
            None => {}
        }
        // The A/B comparison, the family's: Space walks between the live
        // document and the one the rack last gave up — by a save or a load;
        // Escape, while away, returns home and keeps the memory for the
        // next step; Enter settles the picture underfoot down as current,
        // with the load's contract — the undo stack goes with the road
        // travelled. None of the three belongs to the rack while a list, a
        // name field or the dB editor has the keys, or a drag is on its
        // way. A step here is a whole chain coming down and going back up:
        // that is what a rack-sized picture costs, said slowly and truly
        // rather than quickly and falsely.
        let space = ctx.key_down(frost::KeyCode::Space);
        if self.choosing.is_none()
            && self.overlay.is_none()
            && self.gain_edit.is_none()
            && self.drag.is_none()
            && !popup_was_open
        {
            if space && !self.was_space {
                let live = rack.document_text();
                if let Some(nice_common::presets::Payload::Text(home)) =
                    self.compare.toggle(rack.preset_name.clone(), live)
                {
                    self.wear_document(rack, home);
                }
            } else if ctx.key_down(frost::KeyCode::Enter) && self.compare.comparing() {
                // Enter on a remembered picture: it becomes the current
                // one, under its own name, and the comparison settles —
                // the load's contract, discharged the load's way.
                if let Some(name) = self.compare.commit() {
                    rack.preset_name = name.clone();
                    self.history = Default::default();
                    let news = match name {
                        Some(name) => format!("Selected preset {name}"),
                        // The remembered picture may have belonged to no
                        // slot: the name row already reads `live`, and the
                        // news says no more than it.
                        None => "Kept the current picture".to_owned(),
                    };
                    rack.message = news;
                }
            } else if ctx.key_down(frost::KeyCode::Escape) && self.compare.comparing() {
                // Escape is a way back, not a way out: the current picture
                // goes back on the rack and the memory stays for the next
                // step, carrying whatever was edited while it was shown.
                let live = rack.document_text();
                if let Some(nice_common::presets::Payload::Text(home)) = self.compare.escape(live) {
                    self.wear_document(rack, home);
                }
            }
        }
        if self.hosted {
            // A rack standing in a host has no idle beat. The hook that gives the
            // standalone one — `native_about_to_wait`, where the card editors are
            // serviced and `tick` runs — is a winit hook, and a rack drawn inside
            // somebody else's window has no winit loop to ask. So the panel's frames
            // are this rack's only steady heartbeat, and without one here a rack whose
            // transport is stopped would sit with a chain build half-finished and a
            // card's byte-states uncollected, waiting on a caller that is calling
            // nothing. The same door the idle beat walks, with the same throttle
            // inside it: the picture leaves the rack every two seconds at most, not
            // every frame. And at the end of the frame rather than the start, because
            // that is the standing relation between a beat and a drawing: what the next
            // frame shows is what this one's work produced.
            rack.tick();
        }
        self.was_space = space;
        self.render_paint
            .observe(own_begun.elapsed().as_secs_f64() * 1000.0);
    }
}

impl Drop for RackUi {
    fn drop(&mut self) {
        // The panel goes away, and the card windows it was holding would
        // stand on the desktop with no rack behind them. Each comes down the
        // way a title-bar close takes it down: the editor closed through the
        // host first, the plugin told its view came down while its instance
        // is still reachable, then the frame. A rack already out of this
        // thread's hands is past being told; the session's own drop closes
        // what it still holds.
        let mut frames = std::mem::take(&mut self.frames);
        self.rack.hold(|rack| frames.close_all(rack));
    }
}

impl RackUi {
    /// Open one card's own window — or bring the standing one back and to
    /// the front, which is what the same card clicked twice means.
    ///
    /// True when the card has a window now; false when it could not be given
    /// one, which is the canvas's cue to fall back to the parameter overlay
    /// — the click's old answer, kept for exactly the cases a window cannot
    /// cover: a plugin that refuses the embed, and every platform whose
    /// frame doors are not built. The new frame is owned by the host's own
    /// top-level window — the panel's window names the ancestry, weakly, and
    /// `None` from that door (none yet, or the host took it back, or a
    /// platform with no such windows to name) is no owner and so no frame.
    fn open_card_window(&mut self, rack: &mut Runtime, id: NodeId, scale: f32) -> bool {
        let Some(window) = (self.panel_window)() else {
            return false;
        };
        #[cfg(target_os = "macos")]
        {
            let _ = scale;
            self.frames.open(rack, id, &window)
        }
        #[cfg(target_os = "linux")]
        {
            // X11 needs no ancestor to answer to: the frames these doors
            // make are top-levels pumped by the editor loop, and the one
            // fact worth having from the panel is that a panel stands at
            // all — which the guard above just asked.
            let _ = (window, scale);
            self.frames.open(rack, id, scale)
        }
        #[cfg(windows)]
        {
            rack_window_input::root_window(&window)
                .is_some_and(|owner| self.frames.open(rack, id, scale, owner))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = (window, scale);
            false
        }
    }

    /// The hosted click's own fallback, spoken the same way whether the
    /// refusal was instant (a frame this platform cannot make) or late
    /// (a frame the editor loop could not make, or a plugin that refused
    /// the embed): the parameter overlay on the canvas this rack does own,
    /// and the sentence saying what stands in for what.
    fn refuse_card_window(&mut self, rack: &mut Runtime, id: NodeId, why: Option<&str>) {
        self.overlay = Some(id);
        self.parameter_scroll = 0.0;
        let name = rack
            .cards
            .iter()
            .find(|card| card.id == id)
            .map_or_else(|| "That card".to_string(), |card| card.name.clone());
        rack.message = match why {
            Some(why) => format!(
                "{name} - its window could not be opened here: {why}; its parameters are here"
            ),
            None => {
                format!("{name} - its window could not be opened here: its parameters are here")
            }
        };
    }
}

/// One of the ward page's chips: a word that stands for a program
/// choice. Chosen chips wear the ward's amber, hot ones the live green,
/// and a press on the word is the pick — the chip reports it so the page
/// can move the draft, the same way the settings page's rows answer where
/// they are drawn.
#[allow(clippy::too_many_arguments)]
fn ward_chip(
    ctx: &mut Context,
    font: &Arc<[u8]>,
    mouse: Option<[f32; 2]>,
    label: &str,
    x: f32,
    y: f32,
    chosen: bool,
    clicked: bool,
    size: f32,
) -> bool {
    let half = ctx.text_width(font, label, size, 650.0) / 2.0 + 10.0;
    let hot = hit(mouse, x, y, half, size * 0.8);
    ctx.rectangle(
        x,
        y,
        half,
        size * 0.75,
        if hot {
            style::PANEL_HOVER
        } else {
            style::PANEL
        },
        0.4,
    );
    ctx.text(
        x,
        y,
        font,
        label,
        size,
        650.0,
        if chosen {
            style::AMBER
        } else if hot {
            style::LIVE
        } else {
            style::MUTED
        },
        0.42,
    );
    clicked && hot
}

/// The hertz a column header wears: thousands get the kilo-word, and
/// nothing wears digits it did not earn.
fn ward_hz(hz: f64) -> String {
    if hz >= 1_000.0 {
        let k = hz / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{:.0}k", k)
        } else {
            format!("{:.1}k", k)
        }
    } else {
        format!("{:.0}", hz)
    }
}

impl RackUi {
    /// The ward panel: the program's chips, the live status, and the
    /// table the audio thread is filling. Drawn the way the settings page
    /// is — the whole window, its own clicks, Escape as Back — and for the
    /// same reason: a measurement wants the operator's eye, not a corner.
    fn ward_page(
        &mut self,
        rack: &mut Runtime,
        ctx: &mut Context,
        clicked: bool,
        w: f32,
        h: f32,
        mouse: Option<[f32; 2]>,
    ) {
        let ward = rack.surg.clone();
        let fit = (w / 900.0).min(h / 660.0).max(0.45);
        let size = 15.0 * fit;
        let lx = -w / 2.0 + 24.0 * fit;
        let mut y = h / 2.0 - 36.0 * fit;
        let step = 30.0 * fit;
        let font = self.font.clone();

        // What the ward stands on, in its own words: the state atom says
        // what the next block will do, the target says whose card it will
        // do it to, and the progress says how much of the promise is kept.
        let state = ward.state();
        let (done, total) = ward.progress();
        let aimed = ward.target().map(|id| {
            rack.cards
                .iter()
                .find(|card| card.id == id)
                .map_or_else(|| "a card gone".to_string(), |card| card.name.clone())
        });

        // The title says who is under the lens, or that nobody is yet.
        let title = match &aimed {
            Some(name) => format!("SURG — {name}"),
            None if self.surg_aim => "SURG — aiming".to_string(),
            None => "SURG".to_string(),
        };
        ctx.text(0.0, y, &font, title, 24.0 * fit, 700.0, style::TEXT, 0.9);
        y -= step;
        let note = if ward.retired() {
            "the chain rebuilt at a new rate and retired the session — aim again"
        } else if matches!(
            state,
            crate::surg::State::Settling
                | crate::surg::State::Measuring
                | crate::surg::State::Clicking
        ) {
            "the ward is reading: the tone rides the rack's output until the last step"
        } else if self.surg_aim {
            "click a card in the rack: it will wear the lens and the ward will run"
        } else {
            "set the program, then aim the lens at a card or run the last one again"
        };
        ctx.text(
            0.0,
            y,
            &font,
            note,
            13.0 * fit,
            550.0,
            if ward.retired() {
                style::AMBER
            } else {
                style::MUTED
            },
            0.85,
        );
        y -= step * 1.4;

        // The program's chips, in the words the witnesses speak in. Every
        // chip moves the draft; a running ward keeps the program it was
        // armed with, and the table below belongs to that one.
        let d = &mut self.surg_draft;
        let chip = |label: &str, x: &mut f32, chosen: bool, y: f32, ctx: &mut Context| {
            let pressed = ward_chip(ctx, &font, mouse, label, *x, y, chosen, clicked, size);
            let width = ctx.text_width(&font, label, size, 650.0);
            *x += width + 20.0 * fit;
            pressed
        };
        let row = |label: &str, y: f32, ctx: &mut Context| {
            let width = ctx.text_width(&font, label, size, 550.0);
            ctx.text(
                lx + width / 2.0,
                y,
                &font,
                label,
                size,
                550.0,
                style::TEXT,
                0.9,
            );
        };
        let label_x = {
            let width = ctx.text_width(&font, "Ladder", size, 550.0);
            lx + width + 40.0 * fit
        };
        row("Band", y, ctx);
        let mut cx = label_x;
        for (lo, hi, label) in [
            (80.0, 8_000.0, "guitar 80–8k"),
            (60.0, 12_000.0, "wide 60–12k"),
            (20.0, 20_000.0, "full 20–20k"),
        ] {
            if chip(
                label,
                &mut cx,
                (d.from_hz - lo).abs() < 1.0 && (d.to_hz - hi).abs() < 1.0,
                y,
                ctx,
            ) {
                d.from_hz = lo;
                d.to_hz = hi;
            }
        }
        y -= step;
        row("Stops", y, ctx);
        let mut cx = label_x;
        for stops in [6, 12, 18, 24] {
            if chip(&format!("{stops}"), &mut cx, d.stops == stops, y, ctx) {
                d.stops = stops;
            }
        }
        y -= step;
        row("Ladder", y, ctx);
        let mut cx = label_x;
        for (from, to, rungs, label) in [
            (-48.0, -6.0, 3, "−48…−6 ×3"),
            (-24.0, 0.0, 2, "−24…0 ×2"),
            (-12.0, -12.0, 1, "one −12"),
        ] {
            let chosen =
                (d.from_db - from).abs() < 0.01 && (d.to_db - to).abs() < 0.01 && d.rungs == rungs;
            if chip(label, &mut cx, chosen, y, ctx) {
                d.from_db = from;
                d.to_db = to;
                d.rungs = rungs;
            }
        }
        if chip(
            if d.latency { "click ✓" } else { "click" },
            &mut cx,
            d.latency,
            y,
            ctx,
        ) {
            d.latency = !d.latency;
        }
        y -= step * 1.4;

        // The live status: one line the audio thread's atomics answer,
        // read fresh every frame like every meter on the rack.
        let status = match state {
            crate::surg::State::Idle if self.surg_aim => {
                "the lens is up for the next click".to_string()
            }
            crate::surg::State::Idle => "the lens is down".to_string(),
            crate::surg::State::Settling => format!("settling {done}/{total}"),
            crate::surg::State::Measuring => format!("measuring {done}/{total}"),
            crate::surg::State::Clicking => "chasing the click".to_string(),
            crate::surg::State::Done => format!("read — {total} steps"),
        };
        ctx.text(
            0.0,
            y,
            &font,
            status,
            16.0 * fit,
            650.0,
            if state == crate::surg::State::Done {
                style::GREEN
            } else if state == crate::surg::State::Idle {
                style::MUTED
            } else {
                style::AMBER
            },
            0.9,
        );
        y -= step;
        if let Some(samples) = ward.latency() {
            let ms = if rack.live_rate > 0.0 {
                samples as f64 * 1_000.0 / rack.live_rate
            } else {
                0.0
            };
            ctx.text(
                0.0,
                y,
                &font,
                format!("click flight: {samples} samples — {ms:.2} ms"),
                14.0 * fit,
                550.0,
                style::TEXT,
                0.9,
            );
            y -= step;
        }

        // The table: the ward's own program (not the draft — a draft edit
        // must not reinterpret a standing table), rung by rung. `·` is a
        // step not yet read, `—` one whose fundamental never came: the
        // difference is between patience and a number nobody earned.
        if let Some(program) = ward.program() {
            let stops = program.stops.min(crate::surg::MAX_STOPS);
            let rungs = program.rungs.min(crate::surg::MAX_RUNGS);
            let cw = (((w - 48.0 * fit) / stops as f32) - 6.0).clamp(26.0 * fit, 68.0 * fit);
            let csize = size.min(cw / 2.7);
            let first = cw / 2.0 + 24.0 * fit;
            let hz = nice_surg::plan::stops(rack.live_rate, program.from_hz, program.to_hz, stops);
            let column =
                |i: usize| first + (i as f32 + 0.5) * (cw + 6.0) - stops as f32 * (cw + 6.0) / 2.0;
            let cell = |label: String, x: f32, cy: f32, color: frost::Color, ctx: &mut Context| {
                ctx.text(x, cy, &font, label, csize, 550.0, color, 0.9);
            };
            let mark = |label: &str, y: f32, ctx: &mut Context| {
                let width = ctx.text_width(&font, label, size, 550.0);
                ctx.text(
                    lx + width / 2.0,
                    y,
                    &font,
                    label,
                    size,
                    550.0,
                    style::MUTED,
                    0.9,
                );
            };
            mark("dB", y, ctx);
            for (i, stop) in hz.iter().enumerate().take(stops) {
                cell(ward_hz(stop.frequency), column(i), y, style::MUTED, ctx);
            }
            y -= step * 0.9;
            for rung in 0..rungs {
                let level = if program.rungs == 1 {
                    program.from_db
                } else {
                    program.from_db
                        + (program.to_db - program.from_db) * rung as f64
                            / (program.rungs - 1) as f64
                };
                let word = format!("{level:.0} dB");
                let width = ctx.text_width(&font, word.as_str(), size, 550.0);
                ctx.text(
                    lx + width / 2.0,
                    y,
                    &font,
                    word,
                    size,
                    550.0,
                    style::TEXT,
                    0.9,
                );
                for stop in 0..stops {
                    let read = match ward.step(rung, stop) {
                        None => ("·".to_string(), style::EMPTY),
                        Some(step) if step.gain_db.is_nan() => ("—".to_string(), style::MUTED),
                        Some(step) => (format!("{:+.1}", step.gain_db), style::TEXT),
                    };
                    cell(read.0, column(stop), y, read.1, ctx);
                }
                y -= step * 0.9;
            }
            y -= step * 0.4;
            mark("THD", y, ctx);
            for stop in 0..stops {
                let read = match ward.step(0, stop) {
                    None => ("·".to_string(), style::EMPTY),
                    Some(step) if step.thd.is_nan() => ("—".to_string(), style::MUTED),
                    Some(step) => (format!("{:.1}%", step.thd * 100.0), style::TEXT),
                };
                cell(read.0, column(stop), y, read.1, ctx);
            }
            y -= step * 0.9;
            for rung in 1..rungs {
                for stop in 0..stops {
                    let read = match ward.step(rung, stop) {
                        None => ("·".to_string(), style::EMPTY),
                        Some(step) if step.thd.is_nan() => ("—".to_string(), style::MUTED),
                        Some(step) => (format!("{:.1}%", step.thd * 100.0), style::TEXT),
                    };
                    cell(read.0, column(stop), y, read.1, ctx);
                }
                y -= step * 0.9;
            }
        }

        // The four words at the bottom, in the settings page's places:
        // Back left, the ward's own verbs right.
        let by = -h / 2.0 + 30.0 * fit;
        let escape = ctx.key_down(frost::KeyCode::Escape);
        let escaped = escape && !self.surg_esc;
        self.surg_esc = escape;
        let back = hit(mouse, -w / 2.0 + 90.0 * fit, by, 55.0 * fit, 14.0 * fit);
        let aim = hit(mouse, w / 2.0 - 52.0 * fit, by, 40.0 * fit, 14.0 * fit);
        let run = hit(mouse, w / 2.0 - 132.0 * fit, by, 36.0 * fit, 14.0 * fit);
        let stop = hit(mouse, w / 2.0 - 206.0 * fit, by, 34.0 * fit, 14.0 * fit);
        for (label, x, half, hot) in [
            ("BACK", -w / 2.0 + 90.0 * fit, 55.0 * fit, back),
            ("AIM", w / 2.0 - 52.0 * fit, 40.0 * fit, aim),
            ("RUN", w / 2.0 - 132.0 * fit, 36.0 * fit, run),
            ("STOP", w / 2.0 - 206.0 * fit, 34.0 * fit, stop),
        ] {
            ctx.rectangle(
                x,
                by,
                half,
                14.0 * fit,
                if hot {
                    style::PANEL_HOVER
                } else {
                    style::PANEL
                },
                0.4,
            );
            ctx.text(
                x,
                by,
                &font,
                label,
                size,
                650.0,
                if hot { style::AMBER } else { style::TEXT },
                0.42,
            );
        }
        if !(clicked || escaped) {
            return;
        }
        if escaped || back {
            // Back lowers the lens: a tone left running behind a closed
            // page is a wrong number no one is watching. The table stays
            // readable when the page reopens, until the next arm.
            rack.surg_disarm();
            rack.surg.acknowledge_retired();
            self.surg_page = false;
            self.surg_aim = false;
        } else if aim {
            self.surg_aim = true;
            self.surg_page = false;
            rack.message = "the ward is aimed at the next card you click".to_string();
        } else if run {
            match ward.target() {
                None => rack.message = "aim the lens at a card first".to_string(),
                Some(id) => {
                    let name = rack
                        .cards
                        .iter()
                        .find(|card| card.id == id)
                        .map_or_else(|| "the card".to_string(), |card| card.name.clone());
                    match rack.surg_arm(id, self.surg_draft) {
                        Ok(()) => rack.message = format!("the ward reads {name}"),
                        Err(why) => rack.message = why,
                    }
                }
            }
        } else if stop {
            rack.surg_disarm();
            rack.message = "the lens is lowered".to_string();
        }
    }
}

impl RackUi {
    fn draw_parameters(
        &mut self,
        rack: &mut Runtime,
        ctx: &mut Context,
        id: NodeId,
        clicked: bool,
        down: bool,
    ) {
        let (w, h) = ctx.size();
        ctx.rectangle(
            0.0,
            0.0,
            w / 2.0,
            h / 2.0,
            Color {
                a: 0.94,
                ..style::BACKDROP
            },
            0.7,
        );
        let name = rack
            .cards
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.as_str())
            .unwrap_or("Plugin");
        ctx.text(
            0.0,
            h / 2.0 - 36.0,
            &self.font,
            format!("{} — controls", short(name, 36)),
            22.0,
            650.0,
            style::TEXT,
            0.8,
        );
        ctx.text(
            w / 2.0 - 35.0,
            h / 2.0 - 35.0,
            &self.font,
            "×",
            24.0,
            600.0,
            style::TEXT,
            0.8,
        );
        if ctx.key_down(frost::KeyCode::Escape)
            || (clicked
                && hit(
                    ctx.mouse_position(),
                    w / 2.0 - 35.0,
                    h / 2.0 - 35.0,
                    20.0,
                    20.0,
                ))
        {
            self.overlay = None;
            rack.persist_document();
            return;
        }
        let parameters = rack
            .session
            .as_mut()
            .map(|s| s.parameters(id))
            .unwrap_or_default();
        let visible = ((h - 145.0) / 56.0).max(1.0) as usize;
        self.parameter_scroll = (self.parameter_scroll - ctx.mouse_wheel())
            .clamp(0.0, parameters.len().saturating_sub(visible) as f32);
        let start = self.parameter_scroll as usize;
        if parameters.is_empty() {
            ctx.text(
                0.0,
                0.0,
                &self.font,
                "No exposed parameters",
                20.0,
                500.0,
                style::CAPTION,
                0.8,
            );
        }
        let x = 90.0;
        let half = (w / 2.0 - 130.0).max(30.0);
        for (row, param) in parameters.iter().skip(start).take(visible).enumerate() {
            let y = h / 2.0 - 104.0 - row as f32 * 56.0;
            let label = if param.module.is_empty() {
                param.name.clone()
            } else {
                format!("{}/{}", param.module, param.name)
            };
            ctx.text(
                -w / 2.0 + 125.0,
                y,
                &self.font,
                short(&label, 22),
                15.0,
                550.0,
                style::TEXT,
                0.8,
            );
            let normalized = if param.max > param.min {
                ((param.value - param.min) / (param.max - param.min)).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            ctx.rectangle(x, y - 10.0, half, 3.0, style::PANEL, 0.8);
            ctx.circle(
                x - half + 2.0 * half * normalized,
                y - 10.0,
                6.0,
                if param.readonly {
                    style::DISABLED
                } else {
                    style::GREEN
                },
                0.81,
            );
            ctx.text(
                x,
                y + 11.0,
                &self.font,
                short(&param.text, 42),
                14.0,
                500.0,
                style::TEXT,
                0.81,
            );
            if down
                && !param.readonly
                && hit(ctx.mouse_position(), x, y - 10.0, half, 12.0)
                && param.max > param.min
            {
                let mx = ctx.mouse_position().unwrap()[0];
                let value = param.min
                    + (((mx - x + half) / (2.0 * half)).clamp(0.0, 1.0) as f64)
                        * (param.max - param.min);
                if let Some(session) = &mut rack.session
                    && let Err(error) = session.set_parameter(id, param.id, value)
                {
                    rack.message = error;
                }
            }
        }
        ctx.text(
            0.0,
            -h / 2.0 + 28.0,
            &self.font,
            short(&rack.message, 85),
            14.0,
            500.0,
            style::AMBER,
            0.8,
        );
    }
}

fn draw_details(ctx: &mut Context, font: &Arc<[u8]>, card: &Card) {
    let Some([mx, my]) = ctx.mouse_position() else {
        return;
    };
    let (w, h) = ctx.size();
    let rows = [
        format!("{}  {}", card.name, card.details.version),
        format!("Vendor: {}", card.details.vendor),
        format!("{} → {}", card.inputs, card.outputs),
        card.details.description.clone(),
        card.path.display().to_string(),
    ];
    let half = (w / 2.0 - 16.0).min(330.0);
    let x = (mx + half + 15.0).clamp(-w / 2.0 + half + 8.0, w / 2.0 - half - 8.0);
    let y = (my + 75.0).clamp(-h / 2.0 + 70.0, h / 2.0 - 70.0);
    ctx.rectangle(x, y, half, 65.0, style::FLOAT, 0.9);
    for (i, row) in rows.iter().enumerate() {
        ctx.text(
            x,
            y + 44.0 - i as f32 * 22.0,
            font,
            short(row, (half / 4.6) as usize),
            14.0,
            550.0,
            style::TEXT,
            0.91,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::audio::card_wire_key;
    /// Fixture lanes spanning the whole stage — the shape the rack drew
    /// before a lane owned its own span. The stage runs as wide as its
    /// longest lane, so every lane reaches from split to merge exactly
    /// as the old bare chain-of-chains shape meant it did.
    fn spanning(rows: &[&[u64]]) -> Vec<GuiLane> {
        let width = rows.iter().map(|row| row.len()).max().unwrap_or(1).max(1);
        rows.iter()
            .map(|row| GuiLane {
                ids: row.iter().map(|id| NodeId(*id)).collect(),
                start: 0,
                end: width,
            })
            .collect()
    }
    #[test]
    fn the_title_bar_says_which_preset_and_whether_it_is_kept() {
        // The caption is the only place a rack speaks to a player who is
        // not looking at it, and it says three true things: what it wears —
        // or `live` while it wears its own unsaved work — whether anything
        // is unkept, which is a fact about the undo stack rather than a
        // mood, and what just happened, for as long as it is still news.
        // A fourth rides along only while a transport runs: the xrun tally.
        assert_eq!(caption(None, false, None, None), "Nice Rack — live");
        assert_eq!(caption(Some("warm"), false, None, None), "Nice Rack — warm");
        assert_eq!(
            caption(Some("warm"), true, None, None),
            "Nice Rack — warm *",
            "work no save has kept is marked, in the family's one way"
        );
        assert_eq!(
            caption(None, true, Some("Loaded the default picture"), None),
            "Nice Rack — live * — Loaded the default picture"
        );
        // And the hosted rack draws the very same sentence without the
        // address on the front: one mouthful, two mouths — the title bar's
        // and the canvas's — must never disagree about what the rack did.
        assert_eq!(status_line(None, false, None, None), "live");
        assert_eq!(
            status_line(Some("warm ⇄ live"), true, Some("Saved preset warm"), None),
            "warm ⇄ live * — Saved preset warm"
        );
        assert_eq!(
            caption(Some("warm"), true, Some("Loaded preset warm"), None),
            format!(
                "Nice Rack — {}",
                status_line(Some("warm"), true, Some("Loaded preset warm"), None)
            )
        );
    }

    #[test]
    fn the_status_line_wears_the_xrun_tally_in_a_fixed_field() {
        // No transport means no tally: a rack that hears nothing wears no
        // zero it never earned (the three-fact sentence above proves it).
        assert_eq!(status_line(None, false, None, None), "live");
        // With a transport open, the tally stands last and eight columns
        // wide, so a counter counting never moves a word before it. Zero
        // is shown, not hidden: a running transport at zero is the good
        // news the player is watching for.
        assert_eq!(
            status_line(None, false, None, Some(0)),
            "live \u{b7} xruns 00000000"
        );
        assert_eq!(
            status_line(Some("warm"), true, Some("Loaded preset warm"), Some(7)),
            "warm * — Loaded preset warm \u{b7} xruns 00000007"
        );
        // The field is the same width from zero up to nine digits' worth,
        // which is the whole claim of "fixed position": the sentence's
        // left edge never twitches as the number counts.
        let small = status_line(None, false, None, Some(1));
        let large = status_line(None, false, None, Some(99_999_999));
        assert_eq!(
            small.chars().count(),
            large.chars().count(),
            "the tally field must not change the sentence's width as it counts"
        );
        assert!(large.ends_with("xruns 99999999"));
    }

    #[test]
    fn a_tapped_control_z_is_read_once_and_shift_turns_it_into_redo() {
        use crate::history::Direction;
        use frost::KeyCode::{ControlLeft, ControlRight, Escape, KeyZ, ShiftLeft, ShiftRight};
        use nice_common::chord::{Chord, Mods};
        // What the rack owns is the mapping from its own key codes onto the
        // chord; the rules the mapping is fed to — which press counts, that a
        // repeat is not a second step, that shift turns the chord round — are
        // tested where they live, in `nice_common::chord`.
        let mut chord = Chord::default();
        let mut ask =
            |code, down, repeat| chord.key(RackUi::chord_key(code), down, repeat, Mods::NONE);
        // Z on its own is a letter the rack has no use for, and so is any key
        // the mapping does not know.
        assert_eq!(ask(Escape, true, false), None);
        assert_eq!(ask(KeyZ, true, false), None);
        let _ = ask(KeyZ, false, false);
        // The chord: either control, and either shift, and the release says
        // nothing.
        let _ = ask(ControlLeft, true, false);
        assert_eq!(ask(KeyZ, true, false), Some(Direction::Undo));
        assert_eq!(ask(KeyZ, false, false), None);
        let _ = ask(ControlLeft, false, false);
        let _ = ask(ControlRight, true, false);
        let _ = ask(ShiftRight, true, false);
        assert_eq!(ask(KeyZ, true, false), Some(Direction::Redo));
        let _ = ask(KeyZ, false, false);
        let _ = ask(ShiftRight, false, false);
        let _ = ask(ShiftLeft, true, false);
        let _ = ask(ControlRight, false, false);
        let _ = ask(ControlLeft, true, false);
        assert_eq!(ask(KeyZ, true, false), Some(Direction::Redo));
        // Held keys repeat: one press is one step, however long it is held,
        // and the key has to come up before the next press is a press.
        assert_eq!(ask(KeyZ, true, true), None);
        assert_eq!(ask(KeyZ, true, true), None);
        let _ = ask(KeyZ, false, false);
        // Letting go of shift leaves plain undo, and letting go of control
        // takes the chord away again.
        let _ = ask(ShiftLeft, false, false);
        assert_eq!(ask(KeyZ, true, false), Some(Direction::Undo));
        let _ = ask(KeyZ, false, false);
        let _ = ask(ControlLeft, false, false);
        assert_eq!(ask(KeyZ, true, false), None);
    }

    #[test]
    fn the_command_key_answers_for_control() {
        use frost::KeyCode::{KeyZ, SuperLeft, SuperRight};
        use nice_common::chord::{Chord, Mods};
        let mut chord = Chord::default();
        let mut ask =
            |code, down, repeat| chord.key(RackUi::chord_key(code), down, repeat, Mods::NONE);
        let _ = ask(SuperLeft, true, false);
        assert_eq!(
            ask(KeyZ, true, false),
            Some(crate::history::Direction::Undo),
            "the Mac command key arms the chord, because that is where the thumb is"
        );
        let _ = ask(SuperLeft, false, false);
        let _ = ask(KeyZ, false, false);
        let _ = ask(SuperRight, true, false);
        assert_eq!(
            ask(KeyZ, true, false),
            Some(crate::history::Direction::Undo)
        );
    }

    #[test]
    fn a_ring_drop_names_the_whole_fork_and_a_lane_drop_its_lane() {
        let stages = vec![
            spanning(&[&[1]]),
            spanning(&[&[3, 4], &[5]]),
            spanning(&[&[7]]),
        ];
        let aim = |card: u64, side: Side| Target {
            scope: None,
            card: NodeId(card),
            side,
        };
        // Either ring claims the whole fork, at either end of it…
        assert_eq!(
            fork_lanes(&stages, None, &aim(3, Side::Split)),
            Some(vec![NodeId(3), NodeId(5)])
        );
        assert_eq!(
            fork_lanes(&stages, None, &aim(4, Side::Join)),
            Some(vec![NodeId(3), NodeId(5)])
        );
        // …while a left drop, on a head or not, is just a chain into
        // its lane and spans nothing.
        assert_eq!(fork_lanes(&stages, None, &aim(3, Side::Left)), None);
        // A fork whose lane is half-dragged still spans its survivors,
        // but dragging a whole lane away leaves a single chain: no fork,
        // and no span.
        assert_eq!(
            fork_lanes(&stages, Some(NodeId(4)), &aim(3, Side::Split)),
            Some(vec![NodeId(3), NodeId(5)])
        );
        assert_eq!(
            fork_lanes(&stages, Some(NodeId(5)), &aim(3, Side::Join)),
            None
        );
        // A lone lane is no fork to stand ahead of or behind.
        let chain = vec![spanning(&[&[1, 3]])];
        assert_eq!(fork_lanes(&chain, None, &aim(1, Side::Split)), None);
    }
    #[test]
    fn the_rack_promises_a_drag_only_for_what_the_landing_can_load() {
        // A host window asks this question before the shell commits to a drop,
        // and the answer is shown to the operator as the drag's cursor. So it is
        // the same question the landing asks when the file arrives, asked early,
        // and it is answered by the same function: a rack that promised a photo
        // would owe the operator a card it has no way to build.
        assert!(is_clap(Path::new("C:\\rack\\Nice Echo.clap")));
        assert!(
            is_clap(Path::new("Nice GATE.CLAP")),
            "the shell's case is not the rack's business"
        );
        // A macOS/Linux bundle is a directory whose name carries the extension,
        // and the shell hands over that name, so the answer is the same one.
        assert!(is_clap(Path::new("/plugins/Nice Wah.clap")));
        assert!(!is_clap(Path::new("holiday.jpg")));
        assert!(
            !is_clap(Path::new("clap")),
            "a file called clap is not a CLAP"
        );
        assert!(!is_clap(Path::new("Nice Echo.clap.nam")));
    }
    #[test]
    fn internal_and_external_drops_use_the_same_four_zones() {
        let slots = [
            Slot {
                id: NodeId(1),
                x: 0.0,
                y: 0.0,
            },
            Slot {
                id: NodeId(3),
                x: 224.0,
                y: 0.0,
            },
        ];
        for (point, side) in [
            // High on a card's face, up or down and clear of the middle,
            // the drop asks for a fork of its own around that column.
            ([10.0, 20.0], Side::Above),
            ([-10.0, -20.0], Side::Below),
            ([0.0, 30.0], Side::Above),
            // Low on the face, on the card's own line, the middle still
            // chains — only the up-and-down pull breaks it out.
            ([0.0, 10.0], Side::Right),
            // Held out at the face's corners, the pull is sideways and the
            // lane keeps it: chain into that end.
            ([92.0, 34.0], Side::Right),
            ([-92.0, -34.0], Side::Left),
            // A hair past the face, still in the column, the fork answer
            // goes on: the gap above or below a card is its face's ask.
            ([0.0, 36.0], Side::Above),
            ([-100.0, 0.0], Side::Left),
            ([100.0, 0.0], Side::Right),
            ([0.0, 75.0], Side::Above),
            ([0.0, -75.0], Side::Below),
            // Flung well past a card's side but deeper still vertically,
            // the drop reads as the row it reaches for, not a chain.
            ([110.0, 130.0], Side::Above),
            ([-110.0, 130.0], Side::Above),
            ([-110.0, -130.0], Side::Below),
            ([110.0, -130.0], Side::Below),
            // A shallow diagonal beside a lone card still means chain.
            ([110.0, 40.0], Side::Right),
            ([-110.0, -40.0], Side::Left),
        ] {
            assert_eq!(
                target_at(
                    Some(point),
                    &slots,
                    None,
                    &DropZones::default(),
                    200.0,
                    -150.0,
                    1000.0,
                ),
                Some(Target {
                    scope: None,
                    card: NodeId(1),
                    side
                })
            );
            assert_eq!(
                target_at(
                    Some(point),
                    &slots,
                    Some(NodeId(3)),
                    &DropZones::default(),
                    200.0,
                    -150.0,
                    1000.0
                ),
                Some(Target {
                    scope: None,
                    card: NodeId(1),
                    side
                })
            );
        }
        assert!(
            target_at(
                Some([0.0, 250.0]),
                &slots,
                None,
                &DropZones::default(),
                200.0,
                -150.0,
                1000.0,
            )
            .is_none()
        );
    }
    #[test]
    fn both_rings_guard_every_fork() {
        // A two-lane stage with a card each, its trunk on the middle line:
        // one ring where the lanes fan apart, one where they merge back.
        let groups = vec![spanning(&[&[3], &[5]])];
        let slots = [
            Slot {
                id: NodeId(3),
                x: 224.0,
                y: 70.0,
            },
            Slot {
                id: NodeId(5),
                x: 224.0,
                y: -70.0,
            },
        ];
        let marks = fork_marks(&groups, &slots, 0.0, None);
        assert_eq!(marks.len(), 2);
        let split = junction_x(224.0, false);
        let merge = junction_x(224.0, true);
        assert_eq!(
            (marks[0].anchor, marks[0].x, marks[0].y, marks[0].side),
            (NodeId(3), split, 0.0, Side::Split)
        );
        assert_eq!(
            (marks[1].anchor, marks[1].x, marks[1].y, marks[1].side),
            (NodeId(3), merge, 0.0, Side::Join)
        );
        // The adjacent wire, rather than the circle, inserts outside the fork.
        for mark in &marks {
            let side = mark.side;
            assert!(
                target_at(
                    Some([mark.x, mark.y]),
                    &slots,
                    None,
                    &DropZones {
                        joins: &marks,
                        runs: &[]
                    },
                    200.0,
                    -150.0,
                    1000.0
                )
                .is_none()
            );
            assert_eq!(
                target_at(
                    Some(fork_drop_point(mark)),
                    &slots,
                    None,
                    &DropZones {
                        joins: &marks,
                        runs: &[],
                    },
                    200.0,
                    -150.0,
                    1000.0,
                ),
                Some(Target {
                    scope: None,
                    card: NodeId(3),
                    side
                })
            );
        }
        // Well right of the merge, level with the top lane, the drop chains
        // into that lane as ever.
        assert_eq!(
            target_at(
                Some([merge + 40.0, 70.0]),
                &slots,
                None,
                &DropZones {
                    joins: &marks,
                    runs: &[],
                },
                200.0,
                -150.0,
                1000.0
            ),
            Some(Target {
                scope: None,
                card: NodeId(3),
                side: Side::Right
            })
        );
        // A dragged card never anchors its own fork, and a single-lane stage
        // draws no rings at all.
        let marks = fork_marks(&groups, &slots, 0.0, Some(NodeId(3)));
        assert_eq!(marks.len(), 2);
        assert!(marks.iter().all(|mark| mark.anchor == NodeId(5)));
        assert!(fork_marks(&[spanning(&[&[3]])], &slots, 0.0, None).is_empty());
        // Two forked stages answer for themselves; every local fork gets
        // its own pair of doors.
        let twice = vec![spanning(&[&[3], &[5]]), spanning(&[&[7], &[9]])];
        let twice_slots = [
            Slot {
                id: NodeId(3),
                x: 0.0,
                y: 70.0,
            },
            Slot {
                id: NodeId(5),
                x: 0.0,
                y: -70.0,
            },
            Slot {
                id: NodeId(7),
                x: 224.0,
                y: 70.0,
            },
            Slot {
                id: NodeId(9),
                x: 224.0,
                y: -70.0,
            },
        ];
        let marks = fork_marks(&twice, &twice_slots, 0.0, None);
        assert_eq!(marks.len(), 4);
        assert_eq!(marks[2].anchor, NodeId(7));
        assert_eq!(marks[2].x, junction_x(224.0, false));
        assert_eq!(marks[3].x, junction_x(224.0, true));
        // The preview spans the fork at either door, one survivor per lane.
        let at = |card: u64, side: Side| Target {
            scope: None,
            card: NodeId(card),
            side,
        };
        assert_eq!(
            fork_lanes(&groups, None, &at(3, Side::Split)),
            Some(vec![NodeId(3), NodeId(5)])
        );
        assert_eq!(
            fork_lanes(&groups, None, &at(3, Side::Join)),
            Some(vec![NodeId(3), NodeId(5)])
        );
        // Dragging a whole lane away collapses the span to a chain.
        assert_eq!(
            fork_lanes(
                &[spanning(&[&[3, 4], &[5]])],
                Some(NodeId(5)),
                &at(3, Side::Join)
            ),
            None
        );
    }
    #[test]
    fn a_faces_graze_outranks_the_ring_it_nearests() {
        // The tightest stack of lanes still leaves the split ring's reach
        // clear of the lane faces — and wherever they could touch, the
        // face wins: a graze of a lane head stays inside its lane.
        let groups = vec![spanning(&[&[3], &[5]])];
        let slots = [
            Slot {
                id: NodeId(3),
                x: 224.0,
                y: 58.0,
            },
            Slot {
                id: NodeId(5),
                x: 224.0,
                y: -58.0,
            },
        ];
        let marks = fork_marks(&groups, &slots, 0.0, None);
        let split = junction_x(224.0, false);
        // Junction clearance now keeps the ring away from the card face.
        assert!((135.0 - split).powi(2) + 24.0f32.powi(2) > JOIN_HIT * JOIN_HIT);
        // …and on the near edge of the top lane's head, where it must read
        // as a chain into that lane, not a new stage ahead of the fork.
        assert_eq!(
            target_at(
                Some([135.0, 24.0]),
                &slots,
                None,
                &DropZones {
                    joins: &marks,
                    runs: &[],
                },
                200.0,
                -150.0,
                1000.0
            ),
            Some(Target {
                scope: None,
                card: NodeId(3),
                side: Side::Left
            })
        );
    }
    #[test]
    fn the_shoulder_of_a_lanes_wire_opens_a_lane_of_its_own() {
        // Two cards chained in one lane leave a wire between them with room
        // above and below. A card held by that shoulder reaches for the
        // run's upstream card: the pick answers with that card and the
        // side of the shoulder, and `place` opens the local fork around
        // the upstream card alone — no full-run bracket. A card held level
        // with the wire still threads straight through the lane.
        let groups = vec![spanning(&[&[1, 2]])];
        let slots = [
            Slot {
                id: NodeId(1),
                x: 0.0,
                y: 0.0,
            },
            Slot {
                id: NodeId(2),
                x: 248.0,
                y: 0.0,
            },
        ];
        let frame = Geometry {
            slots: slots.to_vec(),
            input: Slot {
                id: INPUT_JACK,
                x: -248.0,
                y: 0.0,
            },
            output: Slot {
                id: NodeId(MASTER_WIRE_KEY),
                x: 496.0,
                y: 0.0,
            },
            top: 200.0,
            bottom: -150.0,
            flow: 0.0,
            max_vertical: 0.0,
            band: Band::WIDE,
        };
        let runs = wire_runs(&groups, &frame, None, &jacks(Channels::Stereo));
        assert_eq!(runs.len(), 3);
        // The rack's own cards end the chain like any other card, so the
        // wire `IN` feeds and the one reaching `OUT` are runs too, measured
        // from the same card edges as the gap between the pair.
        assert_eq!(
            (runs[0].card, runs[0].to, runs[0].x0, runs[0].x1),
            (INPUT_JACK, NodeId(1), -155.0, -93.0)
        );
        assert_eq!(
            (runs[1].card, runs[1].x0, runs[1].x1, runs[1].y),
            (NodeId(1), 93.0, 155.0, 0.0)
        );
        assert_eq!(
            (runs[2].card, runs[2].to, runs[2].x0, runs[2].x1),
            (NodeId(2), NodeId(MASTER_WIRE_KEY), 341.0, 403.0)
        );
        let pick = |point: [f32; 2]| {
            target_at(
                Some(point),
                &slots,
                Some(NodeId(9)),
                &DropZones {
                    joins: &[],
                    runs: &runs,
                },
                200.0,
                -150.0,
                1000.0,
            )
        };
        assert_eq!(
            pick([124.0, 30.0]),
            Some(Target {
                scope: None,
                card: NodeId(1),
                side: Side::Above
            })
        );
        assert_eq!(
            pick([124.0, -30.0]),
            Some(Target {
                scope: None,
                card: NodeId(1),
                side: Side::Below
            })
        );
        // Level with the wire the chain answer stands: the shoulder is only
        // the air above and below it.
        assert_eq!(
            pick([124.0, 8.0]),
            Some(Target {
                scope: None,
                card: NodeId(1),
                side: Side::Right
            })
        );
        // Inside a column but past the run's shoulder, the card's own
        // gap answer rules: above the card is its fork.
        assert_eq!(
            pick([40.0, 70.0]),
            Some(Target {
                scope: None,
                card: NodeId(1),
                side: Side::Above
            })
        );
        // A card's own stub is never a landing: dragging the head card
        // takes the wire it fed with it, and the pair's run closes too —
        // but the tail's run into `OUT` is a gap of its own and stays open.
        let dragging_head = wire_runs(&groups, &frame, Some(NodeId(1)), &jacks(Channels::Stereo));
        assert_eq!(dragging_head.len(), 1);
        assert_eq!(
            (dragging_head[0].card, dragging_head[0].to),
            (NodeId(2), NodeId(MASTER_WIRE_KEY))
        );
    }
    #[test]
    fn the_gap_before_the_racks_own_out_card_is_a_gap_like_any_other() {
        // The chain's last wire runs into the rack's own `OUT` card. Its
        // bar belongs at that gap's own midpoint, exactly like the bar
        // between two cards, and the hover that opens it is the same one
        // that opens any other serial gap — the end of the chain is not a
        // special case.
        let groups = vec![spanning(&[&[1]])];
        let layout = geometry(&groups, 1040.0, 580.0, 0.0, 0.0);
        let runs = wire_runs(&groups, &layout, None, &jacks(Channels::Stereo));
        assert_eq!(runs.len(), 2);
        let (head, last) = (runs[0], runs[1]);
        let card = layout.slots[0];
        assert_eq!((head.card, head.to), (INPUT_JACK, card.id));
        assert_eq!((last.card, last.to), (card.id, NodeId(MASTER_WIRE_KEY)));
        let slot = layout.slots.iter().find(|slot| slot.id == card.id).unwrap();
        let point = serial_drop_point(
            &Target {
                scope: None,
                card: card.id,
                side: Side::Right,
            },
            slot,
            &runs,
        );
        assert_eq!(point, [(last.x0 + last.x1) / 2.0, card.y]);
        // The bar stands in the open wire, clear of both cards.
        assert!(point[0] > slot.x + CARD_WIDTH / 2.0);
        assert!(point[0] < layout.output.x - CARD_WIDTH / 2.0);
        let zones = DropZones {
            joins: &[],
            runs: &runs,
        };
        assert_eq!(
            target_at(
                Some(point),
                &layout.slots,
                None,
                &zones,
                layout.top,
                layout.bottom,
                1040.0,
            ),
            Some(Target {
                scope: None,
                card: card.id,
                side: Side::Right
            })
        );
        // And its mirror at the head of the chain: the wire from `IN` seats
        // a card to the left of the one it reaches.
        let point = serial_drop_point(
            &Target {
                scope: None,
                card: card.id,
                side: Side::Left,
            },
            slot,
            &runs,
        );
        assert_eq!(point, [(head.x0 + head.x1) / 2.0, card.y]);
        assert_eq!(
            target_at(
                Some(point),
                &layout.slots,
                None,
                &zones,
                layout.top,
                layout.bottom,
                1040.0,
            ),
            Some(Target {
                scope: None,
                card: card.id,
                side: Side::Left
            })
        );
    }
    #[test]
    fn an_empty_racks_one_wire_is_a_gap_like_any_other() {
        // With nothing on it the rack still draws the single wire that joins
        // `IN` to `OUT`, and that wire is where a rack's first plugin lands:
        // it offers one run, its bar stands at the wire's own midpoint, and
        // the pick answers with the chain — an empty rack has no lane to open
        // a parallel around.
        let groups: Vec<Vec<GuiLane>> = Vec::new();
        let layout = geometry(&groups, 1040.0, 580.0, 0.0, 0.0);
        let runs = wire_runs(&groups, &layout, None, &jacks(Channels::Stereo));
        assert_eq!(runs.len(), 1);
        let run = runs[0];
        assert_eq!((run.card, run.to), (INPUT_JACK, NodeId(MASTER_WIRE_KEY)));
        assert_eq!(run.x0, layout.input.x + CARD_WIDTH / 2.0);
        assert_eq!(run.x1, layout.output.x - CARD_WIDTH / 2.0);
        assert_eq!(run.y, layout.flow);
        let target = Target {
            scope: None,
            card: NodeId(MASTER_WIRE_KEY),
            side: Side::Left,
        };
        let point = serial_drop_point(&target, &layout.output, &runs);
        // The same rule as every other gap: the bar stands midway along the
        // open wire, not beside the card it is aimed at.
        assert_eq!(point, [(run.x0 + run.x1) / 2.0, layout.flow]);
        assert_eq!(point[0], (layout.input.x + layout.output.x) / 2.0);
        assert!(point[0] > layout.input.x + CARD_WIDTH / 2.0);
        assert!(point[0] < layout.output.x - CARD_WIDTH / 2.0);
        let zones = DropZones {
            joins: &[],
            runs: &runs,
        };
        let pick = |point: [f32; 2]| {
            target_at(
                Some(point),
                &layout.slots,
                None,
                &zones,
                layout.top,
                layout.bottom,
                1040.0,
            )
        };
        assert_eq!(pick(point), Some(target));
        // Anywhere along the wire, level with it, the chain answer stands.
        assert_eq!(pick([run.x0 + 8.0, run.y]), Some(target));
        // And so it stands by the shoulder, which elsewhere opens a parallel.
        assert_eq!(pick([point[0], run.y + 26.0]), Some(target));
        assert_eq!(pick([point[0], run.y - 26.0]), Some(target));
    }
    #[test]
    fn parallel_cards_are_stacked_and_stages_remain_left_to_right() {
        let groups = vec![spanning(&[&[1], &[3]]), spanning(&[&[5]])];
        let layout = geometry(&groups, 1040.0, 580.0, 0.0, 0.0);
        assert_eq!(layout.slots[0].x, layout.slots[1].x);
        assert!(layout.slots[0].y > layout.slots[1].y);
        assert!(layout.slots[2].x > layout.slots[0].x);
    }
    #[test]
    fn a_slow_drag_trims_finer_than_a_fast_one() {
        // Standing still leaves the trim exactly where it was.
        assert_eq!(gain_drag_delta(0.0, 3.0), 3.0);
        // A slow step — a couple of pixels a frame — stays sub-decibel
        // by design, which is the whole point of the relative drag.
        assert!((1..=2).all(|px| gain_drag_delta(px as f32, 0.0).abs() < 0.15));
        // The response grows super-linearly with drag speed: eight times
        // the pixels land far more than eight times the trim, so a flick
        // sweeps the range a careful drag would take seconds to cross.
        let slow = gain_drag_delta(2.0, 0.0);
        let fast = gain_drag_delta(16.0, 0.0);
        assert!(fast > 8.0 * slow);
        // The trim answers either direction, evenly and monotonically.
        assert!(gain_drag_delta(1.0, 0.0) > 0.0);
        assert_eq!(gain_drag_delta(-1.0, 0.0), -gain_drag_delta(1.0, 0.0));
        for px in 1..20 {
            let px = px as f32;
            assert!(gain_drag_delta(px + 1.0, 0.0) > gain_drag_delta(px, 0.0));
        }
        // And the ±24 dB the track spans bounds any flick.
        assert_eq!(gain_drag_delta(500.0, 20.0), 24.0);
        assert_eq!(gain_drag_delta(-500.0, -20.0), -24.0);
    }
    #[test]
    fn the_editor_accepts_plain_decibel_numbers() {
        assert_eq!(parse_gain("6"), Some(6.0));
        assert_eq!(parse_gain("-3,5"), Some(-3.5));
        assert_eq!(parse_gain(" 30 "), Some(24.0));
        assert_eq!(parse_gain("dB"), None);
        assert_eq!(parse_gain(""), None);
        // "inf" parses as a float, but not as a gain.
        assert_eq!(parse_gain("inf"), None);
    }
    #[test]
    fn the_gain_line_marks_the_trim_on_the_meters_scale() {
        // 6 dB of gain moves the white line 14 px — the same distance
        // the meter's own fill moves for 6 dB, and where the gray marks
        // sit, so the trim reads against the meter's scale directly.
        assert_eq!(gain_line_y(6.0, 0.0) - gain_line_y(0.0, 0.0), 14.0);
        assert_eq!(gain_line_y(0.0, 0.0), 0.0);
        // The line lands where the drag or the editor put it, at any
        // card height.
        for (db, wire_y) in [(-24.0, -140.0), (-12.0, 0.0), (12.0, 7.5), (24.0, 200.0)] {
            let y = gain_line_y(db, wire_y);
            // The line sits exactly where the meter's own 48 dB over
            // 112 px scale puts that gain.
            let scale = wire_y - TRACK_HALF + 2.0 * TRACK_HALF * ((db + 24.0) / 48.0);
            assert!((y - scale).abs() < 1e-4, "{db} dB at {wire_y}");
        }
        // Values past the track ends draw at the ends, like the drag
        // clamps them.
        assert_eq!(gain_line_y(99.0, 0.0), gain_line_y(24.0, 0.0));
        assert_eq!(gain_line_y(-99.0, 0.0), gain_line_y(-24.0, 0.0));
    }
    #[test]
    fn the_trim_readouts_sit_in_the_card_corners() {
        // The output trim lives in the card's bottom-right corner and
        // the input trim in its top-left — each number at the corner of
        // the edge its wire leaves (or enters) — and the two sit exactly
        // opposite each other across the card's centre.
        let out = gain_center(0.0, 0.0, true);
        let input = gain_center(0.0, 0.0, false);
        assert!(out[0] > 0.0 && out[1] < 0.0);
        assert!(input[0] < 0.0 && input[1] > 0.0);
        assert_eq!([out[0], out[1]], [-input[0], -input[1]]);

        // Each box sits a uniform inset inside its corner, on both
        // axes: the card's own colour shows on every side, so the box
        // reads as part of the corner instead of spilling over its
        // border.
        assert!((CARD_WIDTH / 2.0 - out[0].abs() - GAIN_HALF_W - GAIN_INSET).abs() < 1e-3);
        assert!((TRACK_HALF - out[1].abs() - GAIN_HALF_H - GAIN_INSET).abs() < 1e-3);

        // And the field stops short of the meter track it sits under, so
        // a press on the track's inner edge still starts a drag instead
        // of opening the editor.
        let track_inner = wire_box_x(0.0, true).abs() - 4.5;
        assert!(out[0].abs() + GAIN_HALF_W < track_inner);
    }
    #[test]
    fn the_layout_line_hangs_midway_under_the_name() {
        // The `stereo → stereo` line is centred on the midpoint between
        // the plugin's name and the gain readout that shares the card:
        // two lines pinned to the corners, the third hanging between them
        // rather than drifting up to one or down to the other.
        for card_y in [-140.0, 0.0, 7.5, 200.0] {
            let name = card_y + NAME_TEXT_Y;
            let readout = gain_center(0.0, card_y, true)[1];
            let line = layout_text_y(card_y);
            assert!((line - (name + readout) / 2.0).abs() < 1e-4, "at {card_y}");
            // Strictly between the two, so the line can never land on an
            // anchor it is measured between, whatever the card's height.
            assert!(line < name && line > readout, "at {card_y}");
            // The gap is measured inside the card, so scrolling carries
            // name, line and readout along as one piece.
            assert!((line - layout_text_y(0.0) - card_y).abs() < 1e-4);
        }
    }
    #[test]
    fn an_unopened_meter_reads_its_gain_from_the_engine() {
        // The readout stands on every card, and a card whose stub was
        // never clicked has no meter to ask — so its number comes out of
        // the engine's slot table, which is what is actually applying the
        // gain. No wire at all is unity, and a reading is clamped to the
        // ±24 dB the white line has room to draw.
        assert_eq!(engine_gain_db(None), 0.0);
        assert_eq!(engine_gain_db(Some(1.0)), 0.0);
        assert!((engine_gain_db(Some(0.5)) + 6.0206).abs() < 1e-3);
        assert_eq!(engine_gain_db(Some(100.0)), 24.0);
        // A silent wire is `0.0` linear, whose dB is âˆ’âˆž; that is the floor
        // of the scale, not a number to print.
        assert_eq!(engine_gain_db(Some(0.0)), -24.0);
        assert_eq!(engine_gain_db(Some(0.0001)), -24.0);
    }
    #[test]
    fn a_collapsed_card_reads_the_same_trim_as_an_expanded_one() {
        // The corner is the rack's own furniture: it is drawn from the
        // rack's state, never from anything a plugin is asked about, and
        // the meter's expansion is not an input to it. So a wire shows its
        // trim before its stub was ever clicked and while its track is
        // collapsed, and the number does not move when the track opens.
        let expanded = WireMeter {
            peaks: [PeakMeter::new(0); 2],
            gain_db: -6.5,
            open: true,
            open_circuit: false,
        };
        let collapsed = WireMeter {
            peaks: [PeakMeter::new(0); 2],
            gain_db: -6.5,
            open: false,
            open_circuit: false,
        };
        // The engine's copy is deliberately wrong here: where a meter
        // exists, the meter is what the rack reads and re-states.
        assert_eq!(corner_reading(Some(&expanded), Some(9.9)).0, -6.5);
        assert_eq!(corner_reading(Some(&collapsed), Some(9.9)).0, -6.5);
        // And with no meter at all the corner still reads the applied gain.
        assert!((corner_reading(None, Some(0.5)).0 + 6.0206).abs() < 1e-3);
        assert_eq!(corner_reading(None, None), (0.0, false));
    }
    #[test]
    fn a_corner_prints_one_decimal_and_leaves_unity_blank() {
        // The blank is decided on the string the corner would have drawn,
        // not on the float behind it: a trim of −0.04 dB would print
        // `−0.0`, and so stands in the same blank as the exact 0.0 the
        // double-click reset leaves behind.
        assert_eq!(corner_label(0.0, false, false), None);
        assert_eq!(corner_label(-0.0, false, false), None);
        assert_eq!(corner_label(0.04, false, false), None);
        assert_eq!(corner_label(-0.04, false, false), None);
        // A drag is the exception: while it holds the pointer the corner
        // is the drag's live readout, so unity prints too — and the same
        // value with `dragging` back to false, as the release hands it
        // over, falls into the blank again.
        assert_eq!(corner_label(0.0, false, true), Some("+0.0".to_string()));
        assert_eq!(corner_label(-0.04, false, true), Some("-0.0".to_string()));
        // Everywhere else the corner shows one decimal, sign included,
        // and the clamp still prints at both ends of the trim range.
        assert_eq!(corner_label(-0.1, false, false), Some("-0.1".to_string()));
        assert_eq!(corner_label(2.0, false, false), Some("+2.0".to_string()));
        assert_eq!(corner_label(-6.53, false, false), Some("-6.5".to_string()));
        assert_eq!(
            corner_label(-crate::TRIM_DB, false, false),
            Some("-24.0".to_string())
        );
        assert_eq!(
            corner_label(crate::TRIM_DB, false, false),
            Some("+24.0".to_string())
        );
        assert_eq!(corner_label(-6.53, false, true), Some("-6.5".to_string()));
        // An inverted meter always prints: the `Ø` is the operation the
        // terminal performs, and at unity — where the number falls blank —
        // it prints alone, because a sign written in words outlives the
        // number it qualifies. With a trim, one string says both, so the
        // reading and the operation cannot drift apart.
        assert_eq!(corner_label(0.0, true, false), Some("Ø".into()));
        assert_eq!(corner_label(-0.04, true, false), Some("Ø".into()));
        assert_eq!(corner_label(-6.0, true, false), Some("Ø -6.0".into()));
        assert_eq!(corner_label(2.0, true, false), Some("Ø +2.0".into()));
        assert_eq!(corner_label(0.0, true, true), Some("Ø +0.0".into()));
    }

    /// `in → [a] → [b ∥ c] → [d] → out`, the shape `runtime::chain` wires:
    /// stages in series, `b` and `c` in parallel inside the middle one —
    /// every lane spanning its stage, as the rack drew before a lane owned
    /// its own span.
    fn rack() -> Vec<Vec<GuiLane>> {
        vec![
            spanning(&[&[1]]),
            spanning(&[&[3], &[5]]),
            spanning(&[&[7]]),
        ]
    }
    fn covers(from: MeterPos) -> Vec<MeterPos> {
        acknowledged(from, &rack())
    }
    /// Where the rack's own `IN` card stands, in the same units as
    /// [`wire_targets`]: the rack's inset from `left`, plus half a card.
    fn in_x() -> f32 {
        -158.0 + 183.0
    }
    /// Where a stage's card stands, in the same units as [`wire_targets`]: one
    /// column right of the `IN` card, plus [`COLUMN_STEP`] for every column to
    /// its left.
    fn card_x(index: usize) -> f32 {
        in_x() + COLUMN_STEP + index as f32 * COLUMN_STEP
    }
    /// One side of one card's wiring, as the operator can aim at it.
    struct Click {
        card: usize,
        /// The card's own centre, so a test can find its stub box.
        x: f32,
        side: bool,
        y: f32,
        from: f32,
        to: f32,
    }
    /// Every click target in a rack laid out the way the draw pass lays one
    /// out, the cards numbered in the order the pass walks them. `shape` is the
    /// rack's own nesting: one slice per stage, and in it one number per
    /// branch — how many cards that branch chains together — so
    /// `&[&[1], &[2, 1]]` reads `[a] → [(b → c) ∥ d]`. The geometry is the
    /// rack's: a stage on its own sits on the line signals flow at, and a
    /// stage holding several branches hangs them a row apart, centred on that
    /// line; a card in a chain stands a column right of the card feeding it.
    fn wire_targets(shape: &[&[usize]]) -> Vec<Click> {
        let flow = 0.0;
        let row_step = 128.0;
        let widest = |stage: &[usize]| stage.iter().max().copied().unwrap_or(1);
        let mut targets = Vec::new();
        let mut previous_x = wire_box_x(in_x(), true);
        let mut card = 0;
        let mut column = 0;
        for (index, stage) in shape.iter().enumerate() {
            let shared = stage.len() > 1;
            let fed = index > 0;
            let merge = junction_x(card_x(column + widest(stage) - 1), true);
            for (row, length) in stage.iter().enumerate() {
                let y = if shared {
                    flow + (row as f32 - (stage.len() as f32 - 1.0) / 2.0) * row_step
                } else {
                    flow
                };
                for position in 0..*length {
                    let head = position == 0;
                    let tail = position + 1 == *length;
                    let x = card_x(column + position);
                    let chain_in = junction_x(card_x(column + position.saturating_sub(1)), true);
                    let feed_in = if head { previous_x } else { chain_in };
                    let out_end = if !tail { junction_x(x, true) } else { merge };
                    for side in [false, true] {
                        let (from, to) = wire_click(
                            x,
                            side,
                            shared && (if side { tail } else { head }),
                            fed || !head,
                            feed_in,
                            out_end,
                        );
                        targets.push(Click {
                            card,
                            x,
                            side,
                            y,
                            from,
                            to,
                        });
                    }
                    card += 1;
                }
            }
            previous_x = if shared { merge + RING_CLEAR } else { merge };
            column += widest(stage);
        }
        targets
    }
    #[test]
    fn the_walk_of_a_restored_rack_follows_its_expression() {
        // A restored rack walks on the lanes its expression itself declares
        // — the same projection `arrange_flow` seats the cards from, so this
        // is the geometry the rack actually holds after loading a file whose
        // list disagreed with it. The click is the one that failed on the
        // operator's live rack: Echo's output stub, whose Tuner the file
        // still listed upstream, clearing nothing downstream of itself.
        let root = crate::layout::Flow::series(
            [19u64, 25, 11, 21, 17, 3]
                .into_iter()
                .map(crate::layout::Flow::plugin)
                .collect(),
        );
        let stages = root
            .lanes()
            .into_iter()
            .map(|stage| {
                stage
                    .into_iter()
                    .map(|lane| GuiLane {
                        ids: lane.chain,
                        start: lane.start,
                        end: lane.end,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let out = acknowledged(MeterPos::Wire(11, true), &stages);
        for pos in [
            MeterPos::Wire(11, true),
            MeterPos::Wire(21, false),
            MeterPos::Wire(21, true),
            MeterPos::Wire(17, false),
            MeterPos::Wire(17, true),
            MeterPos::Wire(3, false),
            MeterPos::Wire(3, true),
            MeterPos::Wire(MASTER_WIRE_KEY, false),
            MeterPos::MasterOut,
        ] {
            assert!(
                out.contains(&pos),
                "{pos:?} is downstream of the Echo's output and clears with it, whatever the file's order said"
            );
        }
        for pos in [
            MeterPos::Wire(19, false),
            MeterPos::Wire(19, true),
            MeterPos::Wire(25, false),
            MeterPos::Wire(25, true),
            MeterPos::Wire(11, false),
        ] {
            assert!(
                !out.contains(&pos),
                "{pos:?} stands upstream of the clicked wire and owes it nothing"
            );
        }
    }
    #[test]
    fn the_input_card_reports_the_time_before_the_first_card() {
        // The head card's `incoming` is the input path's cost — the capture
        // arriving, its trim, the feeding of the first card — and its
        // `added` is the head card's own work, which the head card reports
        // for itself. So the `IN` card's bar carries the former as its own
        // and drops the latter, and no block means no bar.
        let head = nice_rack_engine::audio::ProcessingTime {
            incoming: 0.25,
            added: 0.4,
        };
        assert_eq!(
            input_load(Some(head)),
            Some(nice_rack_engine::audio::ProcessingTime {
                incoming: 0.0,
                added: 0.25,
            })
        );
        assert_eq!(input_load(None), None);
    }
    #[test]
    fn a_clip_reports_itself_and_everything_the_signal_reaches_after() {
        let out = covers(MeterPos::Wire(1, true));
        for pos in [
            MeterPos::Wire(1, true),
            MeterPos::Wire(3, false),
            MeterPos::Wire(3, true),
            MeterPos::Wire(5, false),
            MeterPos::Wire(5, true),
            MeterPos::Wire(7, false),
            MeterPos::Wire(7, true),
            MeterPos::Wire(MASTER_WIRE_KEY, false),
            MeterPos::MasterOut,
        ] {
            assert!(
                out.contains(&pos),
                "{pos:?} is downstream of a clip at the first card's output, and should have been cleared with it"
            );
        }
        assert_eq!(out.len(), 9, "and nothing else is: {out:?}");
        assert!(
            !out.contains(&MeterPos::Wire(1, false)),
            "the input meter sits before this one, so it never carried the clip"
        );
    }
    #[test]
    fn a_parallel_card_keeps_its_report() {
        // `c` beside `b` in the same stage: the two are branches, and the
        // signal that clipped through `b` never passed through `c`.
        let out = covers(MeterPos::Wire(3, false));
        assert!(
            out.contains(&MeterPos::Wire(3, true)),
            "in and out of the same card are the same signal"
        );
        assert!(out.contains(&MeterPos::Wire(7, true)) && out.contains(&MeterPos::MasterOut));
        for pos in [
            MeterPos::Wire(5, false),
            MeterPos::Wire(5, true),
            MeterPos::Wire(1, false),
            MeterPos::Wire(1, true),
            MeterPos::MasterIn,
        ] {
            assert!(
                !out.contains(&pos),
                "{pos:?} is not downstream of a clip inside card 3"
            );
        }
    }
    #[test]
    fn the_input_meter_answers_for_the_rack_and_the_output_for_nothing() {
        let inwards = covers(MeterPos::MasterIn);
        assert_eq!(
            inwards.len(),
            12,
            "itself, the `IN` jack's own meter, every wire, the output jack's \
             meter, and the output"
        );
        assert!(
            inwards.contains(&MeterPos::Wire(INPUT_JACK.0, true)),
            "the capture is metered twice over, and a clip acknowledged on the \
             panel face must not stay red on the canvas face"
        );
        for id in [1, 3, 5, 7] {
            assert!(inwards.contains(&MeterPos::Wire(id, false)));
            assert!(inwards.contains(&MeterPos::Wire(id, true)));
        }
        assert!(inwards.contains(&MeterPos::Wire(MASTER_WIRE_KEY, false)));
        assert!(inwards.contains(&MeterPos::MasterOut));
        assert_eq!(
            covers(MeterPos::MasterOut),
            vec![MeterPos::MasterOut, MeterPos::Wire(MASTER_WIRE_KEY, false)],
            "nothing is after the end of the chain but the two faces of \
             that end, which acknowledge each other"
        );
    }
    #[test]
    fn the_input_jack_meter_answers_for_the_rack_it_feeds() {
        // The same reading as the panel meter above, standing on the canvas
        // where the operator is looking. Clicking it used to clear itself and
        // the output only, because the `IN` jack is not one of the cards the
        // chain is read from, so the rack stayed red stage after stage with a
        // clip the operator had just acknowledged.
        let inwards = covers(MeterPos::Wire(INPUT_JACK.0, true));
        assert_eq!(
            inwards,
            vec![
                MeterPos::Wire(INPUT_JACK.0, true),
                MeterPos::MasterIn,
                MeterPos::Wire(1, false),
                MeterPos::Wire(1, true),
                MeterPos::Wire(3, false),
                MeterPos::Wire(3, true),
                MeterPos::Wire(5, false),
                MeterPos::Wire(5, true),
                MeterPos::Wire(7, false),
                MeterPos::Wire(7, true),
                MeterPos::Wire(MASTER_WIRE_KEY, false),
                MeterPos::MasterOut,
            ],
            "everything the capture reaches answers for it, in signal order"
        );
        // And the other direction of the same rule: a clip made inside a card
        // never went upstream, so the jack keeps its report.
        assert!(
            !covers(MeterPos::Wire(3, true)).contains(&MeterPos::Wire(INPUT_JACK.0, true)),
            "the `IN` jack is before card 3, so it never carried that clip"
        );
    }
    #[test]
    fn no_meter_is_answered_for_twice() {
        for from in [
            MeterPos::MasterIn,
            MeterPos::MasterOut,
            MeterPos::Wire(INPUT_JACK.0, true),
            MeterPos::Wire(1, false),
            MeterPos::Wire(3, true),
            MeterPos::Wire(7, false),
        ] {
            let out = covers(from);
            let mut sorted = out.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(
                sorted.len(),
                out.len(),
                "the set for {from:?} repeats: {out:?}"
            );
        }
    }
    #[test]
    fn a_meter_no_longer_in_the_layout_owes_only_what_follows_it() {
        // Its card is gone, so there is no stage to be downstream of; the
        // rack's own output — the jack's meter and the panel face above it —
        // still sits after wherever it was.
        let out = acknowledged(MeterPos::Wire(99, false), &rack());
        assert_eq!(
            out,
            vec![
                MeterPos::Wire(99, false),
                MeterPos::Wire(99, true),
                MeterPos::Wire(MASTER_WIRE_KEY, false),
                MeterPos::MasterOut
            ]
        );
    }
    /// The shapes the operator builds with *above/below a wire: parallel*.
    /// Stage one: lane `[1, 3, 4]` runs the full width (columns 0 to 3),
    /// card `5` hangs at column 1 and rejoins at column 2. A clip on `1`'s
    /// wire has passed through `5` as much as through `3`; a clip on `5`'s
    /// output has passed through `4`, standing at the very column where the
    /// dropped lane rejoins — but not through `3`, parallel to it, nor `1`,
    /// upstream of the split.
    #[test]
    fn a_card_dropped_onto_a_wire_is_downstream_of_everything_it_carries() {
        let stages = vec![
            vec![
                GuiLane {
                    ids: vec![NodeId(1), NodeId(3), NodeId(4)],
                    start: 0,
                    end: 3,
                },
                GuiLane {
                    ids: vec![NodeId(5)],
                    start: 1,
                    end: 2,
                },
            ],
            vec![GuiLane {
                ids: vec![NodeId(7)],
                start: 0,
                end: 1,
            }],
        ];
        let faces = |out: &[MeterPos], id: u64| {
            out.contains(&MeterPos::Wire(id, false)) && out.contains(&MeterPos::Wire(id, true))
        };
        let from_first = acknowledged(MeterPos::Wire(1, true), &stages);
        assert!(faces(&from_first, 5), "the dropped card is fed by the wire");
        assert!(
            faces(&from_first, 3) && faces(&from_first, 4),
            "the chain onwards"
        );
        assert!(faces(&from_first, 7) && from_first.contains(&MeterPos::MasterOut));
        // The merge: clicking the dropped card's output owes every card
        // standing where, and after, its wire rejoins the chain.
        let from_dropped = acknowledged(MeterPos::Wire(5, true), &stages);
        assert!(faces(&from_dropped, 4), "the chain onwards from the rejoin");
        assert!(faces(&from_dropped, 7) && from_dropped.contains(&MeterPos::MasterOut));
        assert!(
            !faces(&from_dropped, 3),
            "the card it ran parallel to keeps its report"
        );
        assert!(
            !faces(&from_dropped, 1),
            "and so does the one upstream of the split"
        );
        // And from the chain side: 3's output owes 4 and the dropped card's
        // rejoin onwards, but 5's own red is 5's to acknowledge.
        let from_chain = acknowledged(MeterPos::Wire(3, true), &stages);
        assert!(faces(&from_chain, 4) && faces(&from_chain, 7));
        assert!(
            !faces(&from_chain, 5),
            "the parallel branch keeps its report"
        );
    }
    /// The old shape — several lanes running the stage's whole width — is a
    /// true parallel stage: no lane's trunk carries another's clip until
    /// the stage end, so a click in one branch owes only the later stages.
    #[test]
    fn a_parallel_stages_branch_keeps_its_report_whatever_stands_where() {
        let stages = vec![vec![
            GuiLane {
                ids: vec![NodeId(1), NodeId(2)],
                start: 0,
                end: 2,
            },
            GuiLane {
                ids: vec![NodeId(3), NodeId(4)],
                start: 0,
                end: 2,
            },
        ]];
        let out = acknowledged(MeterPos::Wire(1, true), &stages);
        assert!(faces_in(&out, 2), "its own chain onwards");
        assert!(
            !faces_in(&out, 3) && !faces_in(&out, 4),
            "the sibling branch keeps its report"
        );
    }
    fn faces_in(out: &[MeterPos], id: u64) -> bool {
        out.contains(&MeterPos::Wire(id, false)) && out.contains(&MeterPos::Wire(id, true))
    }
    #[test]
    fn a_collapsed_meter_still_reports_the_clip_it_remembered() {
        // The corner number is red off `clipping`, so a latch has to reach it
        // even though the track is hidden — that is the point of a latch.
        let mut peak = PeakMeter::latching(0);
        peak.tick(-18.0, 1.4, 16);
        for t in (16..4_000).step_by(16) {
            peak.tick(-60.0, -60.0, t);
        }
        assert!(peak.peak_db() < 0.0, "the marker is back in the scale");
        let collapsed = WireMeter {
            peaks: [peak, PeakMeter::new(0)],
            gain_db: 0.0,
            open: false,
            open_circuit: false,
        };
        assert!(
            corner_reading(Some(&collapsed), None).1,
            "the clip is still on record"
        );
        let mut cleared = collapsed;
        cleared.clear_clip();
        assert!(
            !corner_reading(Some(&cleared), None).1,
            "and clicking the meter body is what takes it off"
        );
    }
    #[test]
    fn every_wire_carries_a_meter_before_anyone_opens_one() {
        use std::collections::BTreeMap;
        // The bug this pins: a stub whose track was never clicked had no
        // meter behind it, so it could not detect its own clip and stayed
        // green through anything. Watching a wire is what the rack does on
        // its own; opening a track is the operator's, and the two are not
        // the same act.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [1, 3],
            |_, _| None,
            |_| None,
            |_, _| false,
            |_, _| false,
            0,
        );
        let keys: Vec<(u64, bool)> = meters.keys().copied().collect();
        assert_eq!(keys, vec![(1, false), (1, true), (3, false), (3, true)]);
        for wire in meters.values() {
            assert!(!wire.open, "metered, not on screen");
            assert!(!wire.clipping());
        }
    }
    #[test]
    fn the_master_key_is_never_a_shifted_card_id() {
        // Every GUI talk to `WireLevels` goes through `wire_slot_key`, so
        // this pins its two rules: a card keeps the engine's own key, and
        // the OUT jack keeps the sentinel the engine publishes for it.
        // The old shift, `u64::MAX << 1`, wrapped straight through zero
        // into the card keys — and in a debug build it panics outright.
        for id in [0u64, 1, 4, 9, 1024, (u64::MAX >> 1) - 1] {
            for side in [false, true] {
                assert_eq!(wire_slot_key(id, side), card_wire_key(id, side));
            }
        }
        assert_eq!(wire_slot_key(MASTER_WIRE_KEY, false), Some(MASTER_WIRE_KEY));
        assert_eq!(MASTER_WIRE_KEY, u64::MAX);
    }
    #[test]
    fn the_master_id_is_watched_on_one_side_only() {
        use std::collections::BTreeMap;
        // A card is watched twice, for its two stubs; the jack has one
        // wire — the one leaving it — and an id of `u64::MAX` must not
        // conjure a phantom second meter beside it.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [3, MASTER_WIRE_KEY],
            |_, _| None,
            |key| (key == MASTER_WIRE_KEY).then_some(0.25),
            |_, _| false,
            |_, _| false,
            0,
        );
        let keys: Vec<(u64, bool)> = meters.keys().copied().collect();
        assert_eq!(keys, vec![(3, false), (3, true), (MASTER_WIRE_KEY, false)]);
        assert!(
            (meters[&(MASTER_WIRE_KEY, false)].gain_db + 12.0412).abs() < 0.02,
            "the jack's meter is born at the gain its wire carries: {:?}",
            meters[&(MASTER_WIRE_KEY, false)].gain_db
        );
    }
    #[test]
    fn the_input_jack_is_watched_on_one_side_only() {
        use std::collections::BTreeMap;
        // The IN stub is one wire too — the capture as it enters the rack,
        // after its trim — and id 0 must not conjure a phantom second meter
        // on the card's other face, where no stub is drawn at all. Like the
        // master's, its meter is born at the gain its wire carries, which is
        // the engine key the capture trims under.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [INPUT_JACK.0, 3],
            |_, _| None,
            |key| (Some(key) == card_wire_key(INPUT_JACK.0, true)).then_some(0.5),
            |_, _| false,
            |_, _| false,
            0,
        );
        let keys: Vec<(u64, bool)> = meters.keys().copied().collect();
        assert_eq!(keys, vec![(INPUT_JACK.0, true), (3, false), (3, true)]);
        assert!(
            (meters[&(INPUT_JACK.0, true)].gain_db + 6.0206).abs() < 0.02,
            "the capture meter is born at the trim already in force: {:?}",
            meters[&(INPUT_JACK.0, true)].gain_db
        );
    }
    #[test]
    fn a_meter_nobody_asked_for_adopts_the_trim_already_in_force() {
        use std::collections::BTreeMap;
        // Key 9 is `4 << 1 | true`: the output wire of card 4, held at half
        // by the engine. A meter born around it opens where the gain is, so
        // the white line does not have to be chased down after the fact.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [4],
            |_, _| None,
            |key| (key == 9).then_some(0.5),
            |_, _| false,
            |_, _| false,
            0,
        );
        assert_eq!(meters[&(4, false)].gain_db, 0.0, "an untrimmed wire");
        assert!(
            (meters[&(4, true)].gain_db + 6.0206).abs() < 0.01,
            "and a trimmed one reads its trim: {:?}",
            meters[&(4, true)].gain_db
        );
    }
    #[test]
    fn a_saved_trim_beats_the_engine_when_a_meter_is_born() {
        use std::collections::BTreeMap;
        // Two sources for one number, and the order between them has to be
        // written down somewhere: the rack remembers trims in its settings
        // file, while the engine only knows what it is applying right now.
        // On a cold start the engine is at unity for every wire, so a
        // remembered trim has to win or the restored gain staging would be
        // drawn at 0 dB while the file says otherwise. An unrecorded wire
        // still follows the engine, and one with neither stays at unity.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [7, 8],
            |id, side| (id == 7 && !side).then_some(-9.0),
            |key| (key == (7 << 1 | 1) || key == (8 << 1)).then_some(0.25),
            |_, _| false,
            |_, _| false,
            0,
        );
        assert!(
            (meters[&(7, false)].gain_db + 9.0).abs() < 1e-6,
            "the file's number, not the engine's: {:?}",
            meters[&(7, false)].gain_db
        );
        assert!(
            (meters[&(7, true)].gain_db + 12.0412).abs() < 0.01,
            "unrecorded, so the engine's quarter gain: {:?}",
            meters[&(7, true)].gain_db
        );
        assert!(
            (meters[&(8, false)].gain_db + 12.0412).abs() < 0.01,
            "same for a card the file never mentioned"
        );
        assert_eq!(
            meters[&(8, true)].gain_db,
            0.0,
            "and unity where neither spoke"
        );
    }
    #[test]
    fn a_meter_the_rack_remembered_hot_is_born_reading_past_full_scale() {
        use std::collections::BTreeMap;
        // The mode is one of the wire's facts the rack keeps, so a meter
        // built before any audio has run is born with it — the same door
        // the trim and the break come through, and the same rule: only a
        // new entry reads the memory, an existing one is the operator's.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |_, _| false,
            |id, side| id == 5 && side,
            0,
        );
        let hot = meters.get(&(5, true)).unwrap();
        assert_eq!(hot.peaks[0].latch_over_db(), HOT_DB);
        assert_eq!(hot.peaks[1].latch_over_db(), HOT_DB);
        let plain = meters.get(&(5, false)).unwrap();
        assert_eq!(
            plain.peaks[0].latch_over_db(),
            nice_common::meter::CLIP_DB,
            "and the plain side of the same card reads the family law"
        );
    }
    #[test]
    fn a_hot_meter_carries_a_chosen_overshoot_and_holds_only_its_ceiling() {
        // The law the double-click buys, on the rack's own meter: a crest
        // past full scale inside the budget is content — it stands on the
        // track in the level's own colours and reports nothing — and only
        // the crest past the ceiling stays on the stub for a click.
        let mut wire = new_wire_meter(0.0, true, 0);
        wire.peaks[0].tick(-18.0, 12.0, 16);
        assert!(
            !wire.clipping(),
            "an overshoot inside the budget is content, and content is no report"
        );
        assert!(
            wire.wears_red(),
            "while it lasts it is still the red full scale has always been"
        );
        for t in (32..1_800).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(
            !wire.clipping(),
            "nothing was latched, so nothing stands red after the marker"
        );
        assert!(
            !wire.wears_red(),
            "and the red the peak wore walks down with it"
        );
        wire.peaks[0].tick(-18.0, HOT_DB + 6.0, 2_000);
        for t in (2_016..6_000).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(wire.clipping(), "past the ceiling is still a report");
        wire.clear_clip();
        assert!(!wire.clipping(), "and the click answers it");
    }
    #[test]
    fn a_hot_meter_reads_its_overshoot_red_and_reports_only_its_ceiling() {
        // Two reds on the column and one law under it, and the mode keeps them
        // apart. The part of the bar above full scale, and the peak line while it
        // stands there, are the *reading*: red drawn live, walking back down with
        // the drive that made it. The report is the meter's latch, which the mode
        // moves to +24 dBFS; it reddens the bar whole and holds it for a click.
        // The ground the column stands on is neither of these, see the paint site.
        let mut wire = new_wire_meter(0.0, true, 0);
        wire.peaks[0].tick(-18.0, 12.0, 16);
        assert!(
            lane_red(wire.clipping(), wire.peaks[0].peak_db()),
            "the overshoot the trim asked for is drawn red, bar and marker alike"
        );
        assert!(
            !wire.clipping(),
            "and yet no report, so the ground keeps the colour it has at rest"
        );
        assert!(
            wire.wears_red(),
            "while the stub and the digits go red with it, as plain's do"
        );
        // Back the drive off and the reading's red walks back under the line.
        for t in (32..1_800).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(
            wire.peaks[0].peak_db() < nice_common::meter::CLIP_DB,
            "the marker walked back under full scale"
        );
        assert!(
            !lane_red(wire.clipping(), wire.peaks[0].peak_db()),
            "and the bar's upper part and the marker took their red with it"
        );
        assert!(!wire.wears_red(), "and so did the stub and the digits");
        // The same meter past its ceiling: a report, so the bar is red whole and
        // stays red however far the level falls back, until somebody clicks.
        wire.peaks[0].tick(-18.0, HOT_DB + 6.0, 2_000);
        assert!(wire.clipping(), "past the ceiling is a report");
        assert!(
            lane_red(wire.clipping(), -60.0),
            "the report alone reddens the bar, wherever its level stands"
        );
        assert!(wire.wears_red(), "and so is the rest of the meter");
        for t in (2_016..9_000).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(
            wire.wears_red(),
            "the red outlives the peak and stands for a click"
        );
        assert!(lane_red(wire.clipping(), -60.0), "and the bar holds it");
        wire.clear_clip();
        assert!(!wire.wears_red(), "and the click answers it");
        assert!(
            !lane_red(wire.clipping(), wire.peaks[0].peak_db()),
            "with the bar it was drawn on"
        );
    }
    #[test]
    fn switching_a_meters_mode_moves_the_law_under_the_meter() {
        // The double-click is not a reset: the readings stand, and only
        // the latch line moves. Here the plain law takes the hot meter's
        // still-standing marker back into the reports it holds.
        let mut wire = new_wire_meter(0.0, true, 0);
        wire.peaks[0].tick(-18.0, 12.0, 16);
        wire.set_latch_ceiling(false); // the double-click, back to plain
        wire.peaks[0].tick(-60.0, -60.0, 32);
        assert!(
            wire.clipping(),
            "a +12 dB marker under the plain line is a report"
        );
        for t in (48..4_000).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(
            wire.clipping(),
            "and it is held, the plain way, until clicked"
        );
        wire.clear_clip();
        assert!(!wire.clipping());
    }
    #[test]
    fn a_restart_keeps_the_mode_the_meter_was_running() {
        // Pause restarts a silent meter's lanes; the mode is the operator's
        // reading decision, not part of what the pause silences.
        let mut wire = new_wire_meter(0.0, true, 0);
        wire.restart(1_000);
        assert_eq!(wire.peaks[0].latch_over_db(), HOT_DB);
        let mut wire = new_wire_meter(0.0, false, 0);
        wire.restart(1_000);
        assert_eq!(wire.peaks[0].latch_over_db(), nice_common::meter::CLIP_DB);
    }
    #[test]
    fn a_hot_meter_folds_its_column_at_full_scale() {
        // The mode is a reading decision, not a geometry one: the same
        // 112 px column carries both scales, so the rack's height never
        // depends on which meters run hot. What changes is where levels
        // land in it, and the fold happens at full scale itself.
        // Plain keeps the mapping it has always had, exactly.
        assert_eq!(meter_pos(-60.0, false), 0.0);
        assert_eq!(meter_pos(-24.0, false), 0.5);
        assert_eq!(meter_pos(0.0, false), 1.0);
        assert_eq!(meter_pos(12.0, false), 1.0, "readings pin to the top");
        // Hot: the same floor and the same ceiling pixel, with 0 dBFS at
        // the column's middle — on the wire line, where the stub and the
        // unity gain line already stand — and +24 dBFS on the top edge.
        assert_eq!(meter_pos(-60.0, true), 0.0, "the −48 dB floor unmoved");
        assert_eq!(meter_pos(-48.0, true), 0.0, "and here");
        assert_eq!(meter_pos(0.0, true), 0.5, "full scale is the middle");
        assert_eq!(meter_pos(HOT_DB, true), 1.0, "the ceiling is the top edge");
        assert_eq!(meter_pos(HOT_DB + 6.0, true), 1.0, "and readings pin there");
        // Both halves earn their pixels: below full scale the sixes land
        // every 7 px, where the 48 dB the plain meter spread over the
        // whole column shares its bottom half; above it every 14 px, the
        // plain meter's own pitch, up to the +24 ceiling on the top edge.
        for step in (1..8).map(|step| step as f32) {
            assert_eq!(
                112.0 * meter_pos(-48.0 + step * 6.0, false),
                14.0 * step,
                "plain tick {step} stands on its old pixel"
            );
            assert_eq!(
                112.0 * meter_pos(-48.0 + step * 6.0, true),
                7.0 * step,
                "hot tick below full scale keeps a 7 px pitch"
            );
        }
        for step in (1..5).map(|step| step as f32) {
            assert_eq!(
                112.0 * meter_pos(step * 6.0, true),
                56.0 + 14.0 * step,
                "hot tick above full scale keeps the plain 14 px pitch"
            );
        }
        // Full scale's own position is where a hot meter's bar changes colour,
        // and it is the column's middle: the overshoot half of the bar is drawn
        // red there. A plain meter has no overshoot to show and so no split to
        // draw, its full scale being the column's top edge.
        assert_eq!(bar_split(true), Some(meter_pos(0.0, true)));
        assert_eq!(bar_split(true), Some(0.5), "full scale is the middle");
        assert_eq!(bar_split(false), None, "a plain bar is one colour");
    }
    #[test]
    fn a_hot_meter_reddens_only_the_marks_above_full_scale() {
        // The mode's red belongs to the half of the scale it exists to read.
        // At and below full scale the marks are the plain meter's own — plain
        // colour, plain width, the 0 dBFS mark included, which the mode leaves
        // an ordinary six — and a hot meter's own report brightens none of
        // them.
        for step in (1..9).map(|step| -48.0 + step as f32 * 6.0) {
            assert_eq!(
                mark_color(true, step, false),
                style::WIRE,
                "a hot mark at {step:.0} dB is the plain colour"
            );
        }
        for step in (1..5).map(|step| step as f32 * 6.0) {
            assert_eq!(
                mark_color(true, step, false),
                nice_common::knob::RED,
                "the overshoot above full scale is the mode's mark"
            );
        }
        // A report brightens the whole scale of the meter that latched it —
        // the plain law, kept exactly — and leaves a hot meter's scale alone.
        assert_eq!(mark_color(false, -12.0, true), style::TICK_CLIP);
        assert_eq!(mark_color(true, -12.0, true), style::WIRE);
        assert_eq!(mark_color(true, 12.0, true), nice_common::knob::RED);
        // A plain meter at rest draws what it has always drawn.
        assert_eq!(mark_color(false, -12.0, false), style::WIRE);
    }
    #[test]
    fn a_double_press_lands_on_the_meter_face_open_or_collapsed() {
        use std::collections::BTreeMap;
        // The face is the stub box plus the open track — the same pixels
        // whatever mode the meter reads by, since the mode changes a
        // meter's scale and never its size.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |_, _| false,
            |_, _| false,
            0,
        );
        let track = [10.0, 0.0];
        let key = (5, true);
        // Collapsed: the stub answers, and nothing above it does.
        assert!(meter_face_hit(Some([10.0, 0.0]), track, key, &meters));
        assert!(!meter_face_hit(Some([10.0, 40.0]), track, key, &meters));
        // Open: the column answers up to its top, and no further.
        meters.get_mut(&key).unwrap().open = true;
        assert!(meter_face_hit(Some([10.0, 40.0]), track, key, &meters));
        assert!(!meter_face_hit(Some([10.0, 70.0]), track, key, &meters));
    }
    #[test]
    fn watching_a_wire_leaves_an_expanded_meter_where_it_was() {
        use std::collections::BTreeMap;
        // Called every frame, so it may only ever fill a gap: the trim the
        // operator set, the track they left open and a clip they have not
        // acknowledged are all theirs, not this pass's to reset.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [2],
            |_, _| None,
            |_| None,
            |_, _| false,
            |_, _| false,
            0,
        );
        let wire = meters.get_mut(&(2, true)).unwrap();
        wire.open = true;
        wire.gain_db = -12.0;
        wire.peaks[0].tick(-18.0, 1.4, 16);
        watch_wires(
            &mut meters,
            [2],
            |_, _| Some(4.0),
            |_| None,
            |_, _| false,
            |_, _| false,
            1_000,
        );
        let wire = &meters[&(2, true)];
        assert!(wire.open, "still expanded");
        assert_eq!(wire.gain_db, -12.0, "still the operator's trim");
        assert!(wire.clipping(), "still reporting the clip");
        assert_eq!(meters.len(), 2, "and nothing new was invented");
    }
    #[test]
    fn a_stub_never_opened_still_catches_the_clip_and_holds_it() {
        use std::collections::BTreeMap;
        // Both halves of the report in one: the meter is there from the
        // start, and it is the latching kind, so the red it earns in the
        // dark is still on the stub when the operator finally looks.
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [6],
            |_, _| None,
            |_| None,
            |_, _| false,
            |_, _| false,
            0,
        );
        let wire = meters.get_mut(&(6, false)).unwrap();
        wire.peaks[0].tick(-18.0, 1.4, 16);
        for t in (16..4_000).step_by(16) {
            wire.peaks[0].tick(-60.0, -60.0, t);
        }
        assert!(
            wire.clipping() && !wire.open,
            "red on a meter nobody opened"
        );
        wire.clear_clip();
        assert!(!wire.clipping(), "and one click of that stub clears it");
    }
    #[test]
    fn a_minimised_meter_colours_itself_against_the_gate() {
        use std::collections::BTreeMap;
        let wire = style::WIRE;
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |_, _| false,
            |_, _| false,
            0,
        );
        // Nothing has been played through the rack: a meter that never heard a
        // sample sits at digital silence, well under any gate on offer, and
        // the stub is as bare as it was before the gate existed. A wire with
        // no meter behind it looks exactly the same, which is the point — the
        // stub's colour means "signal", not "meter".
        let quiet = meters.get(&(5, false)).unwrap();
        assert_eq!(stub_color(Some(quiet), -60.0, wire), wire);
        assert_eq!(stub_color(None, -60.0, wire), wire, "meter or none");
        // Something is coming through the input wire now.
        let meter = meters.get_mut(&(5, false)).unwrap();
        for t in (16..=160).step_by(16) {
            meter.peaks[0].tick(-20.0, -20.0, t);
        }
        let loud = meters.get(&(5, false)).unwrap();
        assert!(loud.level_db() > -21.0, "the bar got there");
        assert_eq!(
            stub_color(Some(loud), -60.0, wire),
            LEVEL,
            "and the stub says so"
        );
        // The same stub, the same signal, a gate moved above it: the number is
        // doing the work and not the mere fact that a meter exists.
        assert_eq!(stub_color(Some(loud), -12.0, wire), wire);
        // At the gate is over it. Silence against a gate of -120 dBFS is the
        // case where the two are exactly equal, and it reads as signal.
        let idle = new_wire_meter(0.0, false, 0);
        assert_eq!(stub_color(Some(&idle), -120.0, wire), LEVEL);
        assert_eq!(stub_color(Some(&idle), -119.0, wire), wire);
        // An expanded track adds no colour of its own. The bar on the track
        // already says how much is coming through, and a stub brightened by
        // the mere fact of its track standing open would shout about a
        // control the operator moved while the wire behind it carries
        // nothing. The gate sits above the signal here, so the open flag is
        // the only thing left that could brighten this stub — and it may not.
        let meter = meters.get_mut(&(5, false)).unwrap();
        meter.open = true;
        assert_eq!(
            stub_color(meters.get(&(5, false)), -12.0, wire),
            wire,
            "open over silence is no signal, and so no green"
        );
        // A clip outranks everything. It was latched while the meter was loud, and
        // the red has to survive the long way down through the gate and past
        // it — that fall is exactly the interval in which a plain level rule
        // would have quietly painted the stub grey again.
        let meter = meters.get_mut(&(5, false)).unwrap();
        meter.peaks[0].tick(-20.0, 1.4, 200);
        for t in (216..4_000).step_by(16) {
            meter.peaks[0].tick(-120.0, -120.0, t);
        }
        let burnt = meters.get_mut(&(5, false)).unwrap();
        assert!(burnt.clipping() && burnt.level_db() < -60.0);
        assert_eq!(
            stub_color(Some(burnt), -60.0, wire),
            nice_common::knob::RED,
            "red while the bar is well under the gate"
        );
        burnt.clear_clip();
        assert_eq!(
            stub_color(Some(burnt), -60.0, wire),
            wire,
            "the click answers the report, and the open track keeps no colour back"
        );
        // Close it and nothing changes: the clip was the only
        // thing holding the stub bright and it has drained far below the gate.
        burnt.open = false;
        assert_eq!(
            stub_color(Some(burnt), -60.0, wire),
            wire,
            "red retired with the clip"
        );
    }
    #[test]
    fn a_hot_stub_goes_red_at_full_scale_and_holds_only_its_ceiling() {
        // The red a peak over full scale puts on a stub belongs to full
        // scale and not to the mode: a minimised meter says what its open
        // track says, on either law. What the mode moves is the holding —
        // plain keeps the red until somebody answers it, hot lets it go
        // with the peak unless the crest passed the ceiling.
        let wire = style::WIRE;
        let mut hot = new_wire_meter(0.0, true, 0);
        hot.peaks[0].tick(-18.0, 6.0, 16);
        assert_eq!(
            stub_color(Some(&hot), -60.0, wire),
            nice_common::knob::RED,
            "a hot meter is as quick to the red as a plain one"
        );
        for t in (32..4_000).step_by(16) {
            hot.peaks[0].tick(-120.0, -120.0, t);
        }
        assert_eq!(
            stub_color(Some(&hot), -60.0, wire),
            wire,
            "and an overshoot the trim asked for takes its red with it"
        );
        hot.peaks[0].tick(-18.0, HOT_DB + 6.0, 4_016);
        for t in (4_032..12_000).step_by(16) {
            hot.peaks[0].tick(-120.0, -120.0, t);
        }
        assert_eq!(
            stub_color(Some(&hot), -60.0, wire),
            nice_common::knob::RED,
            "a crest past the ceiling holds its red after the sound left"
        );
        hot.clear_clip();
        assert_eq!(
            stub_color(Some(&hot), -60.0, wire),
            wire,
            "until somebody acknowledges it"
        );
    }
    #[test]
    fn a_meter_is_born_knowing_its_wire_is_open() {
        use std::collections::BTreeMap;
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        // A rack resumed with a cable left open has heard no audio yet, so the
        // engine's slot table holds no key at all. What the file remembered is
        // the only place a stub can learn it is an open circuit, and a meter
        // that had to wait for the first sample would draw one frame of whole
        // wire before the tick pass re-stated the break.
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |id, side| id == 5 && !side,
            |_, _| false,
            0,
        );
        assert!(meters.get(&(5, false)).unwrap().open_circuit);
        assert!(
            !meters.get(&(5, true)).unwrap().open_circuit,
            "and the wire nobody broke is whole"
        );
        // Called again the next frame — as it is, every frame — this leaves
        // what is already there alone. `open_of` reports what was *remembered*;
        // since the first frame the operator may have closed the wire, and the
        // rack's own state is the live one.
        meters.get_mut(&(5, false)).unwrap().open_circuit = false;
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |id, side| id == 5 && !side,
            |_, _| false,
            16,
        );
        assert!(
            !meters.get(&(5, false)).unwrap().open_circuit,
            "a birth reading does not overrule the operator"
        );
    }
    #[test]
    fn a_wire_left_open_wears_amber_and_a_clip_outranks_it() {
        use std::collections::BTreeMap;
        let wire = style::WIRE;
        let mut meters: BTreeMap<(u64, bool), WireMeter> = BTreeMap::new();
        watch_wires(
            &mut meters,
            [5],
            |_, _| None,
            |_| None,
            |_, side| !side,
            |_, _| false,
            0,
        );
        // Grey is what a wire that is passing nothing has always looked like, so
        // it cannot also mean "someone opened this circuit on purpose" — the
        // operator would have no way to tell a break from a rack at rest.
        let broken = meters.get(&(5, false)).unwrap();
        assert_eq!(
            stub_color(Some(broken), -60.0, wire),
            nice_common::knob::AMBER
        );
        assert_eq!(
            stub_color(meters.get(&(5, true)), -60.0, wire),
            wire,
            "the wire still closed next door keeps the plain wire colour"
        );
        // Amber outranks any level the wire might carry: an open circuit with
        // an expanded track must not read as merely idle. The gate is set
        // above anything this meter has heard, and the track stands open —
        // neither changes the answer, because the break colours the stub and
        // nothing else does.
        let meter = meters.get_mut(&(5, false)).unwrap();
        meter.open = true;
        assert_eq!(
            stub_color(meters.get(&(5, false)), -12.0, wire),
            nice_common::knob::AMBER,
            "open by hand, not by volume"
        );
        // A clip outranks amber. The break is a colour the operator chose and
        // can look up again in a second; the peak nobody has acknowledged yet is
        // the one that must not disappear underneath it.
        let meter = meters.get_mut(&(5, false)).unwrap();
        meter.peaks[0].tick(-20.0, 1.4, 200);
        for t in (216..4_000).step_by(16) {
            meter.peaks[0].tick(-120.0, -120.0, t);
        }
        let burnt = meters.get_mut(&(5, false)).unwrap();
        assert!(burnt.open_circuit && burnt.clipping());
        assert_eq!(stub_color(Some(burnt), -60.0, wire), nice_common::knob::RED);
        burnt.clear_clip();
        assert_eq!(
            stub_color(Some(burnt), -60.0, wire),
            nice_common::knob::AMBER,
            "and the break is still there to be read once the clip has been"
        );
    }
    #[test]
    fn breaks_are_fixed_size_at_the_meter_not_the_length_of_the_cable() {
        for end in [30.0, 300.0, 3000.0] {
            let gap = meter_gap(10.0, 0.0, true);
            assert_eq!(gap.start, 10.0 + STUB_HALF);
            assert_eq!(gap.end - gap.start, BREAK_GAP);
            assert_eq!(
                connected_runs(0.0, end, 0.0, &[gap]),
                vec![(0.0, gap.start), (gap.end, end)]
            );
            assert_eq!(connected_runs(0.0, end, 20.0, &[gap]), vec![(0.0, end)]);
        }
        let gap = meter_gap(100.0, 0.0, false);
        assert_eq!(gap.end, 100.0 - STUB_HALF);
        assert_eq!(gap.end - gap.start, BREAK_GAP);
    }
    #[test]
    fn a_meter_to_meter_break_begins_at_the_output_meter() {
        let groups = [spanning(&[&[1, 3]])];
        let frame = geometry(&groups, 1000.0, 700.0, 0.0, 0.0);
        let source = frame
            .slots
            .iter()
            .find(|slot| slot.id == NodeId(1))
            .unwrap();
        let gaps = wire_gaps(&groups, &frame, |id, side| id == 3 && !side);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].start, wire_box_x(source.x, true) + STUB_HALF);
        assert_eq!(gaps[0].end - gaps[0].start, BREAK_GAP);
    }
    #[test]
    fn no_two_wires_ask_for_the_same_click() {
        // Stages in series, branches in parallel, chains within a branch:
        // every shape the draw pass can meet, walked for overlapping claims.
        let shapes: &[&[&[usize]]] = &[
            &[&[1]],
            &[&[1], &[1]],
            &[&[1], &[1], &[1]],
            &[&[1, 1]],
            &[&[1, 1], &[1]],
            &[&[1], &[1, 1]],
            &[&[1], &[1, 1], &[1]],
            &[&[1, 1], &[1, 1]],
            &[&[3]],
            &[&[2], &[1]],
            &[&[1], &[2, 1]],
            &[&[1, 2], &[1]],
            &[&[2, 3]],
            &[&[1], &[2, 1, 2], &[1]],
        ];
        for stages in shapes {
            let targets = wire_targets(stages);
            for (index, wire) in targets.iter().enumerate() {
                let Click {
                    card,
                    x,
                    side,
                    from,
                    to,
                    ..
                } = *wire;
                // A target at least as wide as its own box, so a switch is
                // never reachable only by the two pixels beside it.
                assert!(
                    to - from >= 2.0 * STUB_HALF,
                    "card {card} {side} in {stages:?} has only {} px of wire to aim at",
                    to - from,
                );
                // The box stands inside its own stretch. The box is a target in
                // its own right too, so this is what guarantees an open wire
                // stays as easy to close as it was to open even where the break
                // swallows the line drawn beside it.
                let box_x = wire_box_x(x, side);
                assert!(
                    from <= box_x && box_x <= to,
                    "card {card} {side} in {stages:?} cannot be reached at its own box",
                );
                for other in &targets[index + 1..] {
                    let same_row = (wire.y - other.y).abs() <= 2.0 * BREAK_HALF;
                    let overlaps = from <= other.to && other.from <= to;
                    assert!(
                        !(same_row && overlaps),
                        "{stages:?}: card {card} {side} [{from}..={to}] and card \
                         {} {} [{:?}..={:?}] both claim the same touch",
                        other.card,
                        other.side,
                        other.from,
                        other.to,
                    );
                }
            }
        }
    }
    #[test]
    fn a_parallel_stages_columns_and_spine_belong_to_no_card() {
        // `in → [a] → [b ∥ c] → [d] → out`, with the middle stage shared.
        let stages: &[&[usize]] = &[&[1], &[1, 1], &[1]];
        let targets = wire_targets(stages);
        let claimed = |column: f32| targets.iter().any(|t| t.from <= column && column <= t.to);
        let split = junction_x(card_x(1), false);
        let merge = junction_x(card_x(1), true);
        // The risers stand in these two columns and carry every card in the
        // stage, so neither column may be a wire's: a click aimed at the vertical
        // connection has to open nothing rather than guess which card meant.
        assert!(!claimed(split), "the split column is claimed");
        assert!(!claimed(merge), "the merge column is claimed");
        // The spine feeding them is the same matter one level up: that trunk
        // carries the signal that is about to be shared out, and breaking it
        // would be breaking both cards at once.
        let head = junction_x(card_x(0), true);
        assert!(
            !claimed((head + split) / 2.0),
            "the shared spine is claimed"
        );
        // A card's own short run beside its stub box is still its own.
        let meter = wire_box_x(card_x(1), false);
        assert!(claimed(meter), "a parallel card cannot reach its own box");
        // And the trunk that leaves the merge is one wire again — the
        // merged signal going into one card — so it is that card's input
        // to break. It starts where the collar's clearance ends, so the
        // claim is sought past the rim, and the rim's own air belongs to
        // no wire.
        assert!(
            !claimed(merge + RING_CLEAR / 2.0),
            "a wire crosses the merge collar's air"
        );
        assert!(
            claimed((merge + RING_CLEAR + wire_box_x(card_x(2), false)) / 2.0),
            "the run out of a merge is nobody's"
        );
    }

    #[test]
    fn a_chain_in_a_lone_branch_is_exactly_the_old_serial_stages() {
        // Chained cards stand, and hand their signal on, exactly where the
        // same cards dropped as stage after stage had them: a chain along a
        // lone branch is the old left-to-right run, not a new geometry.
        fn assert_drawn_alike(chained: &[&[usize]], serial: &[&[usize]]) {
            let chained = wire_targets(chained);
            let serial = wire_targets(serial);
            assert_eq!(chained.len(), serial.len());
            for (chained, serial) in chained.iter().zip(&serial) {
                assert_eq!(chained.card, serial.card);
                assert_eq!(chained.side, serial.side);
                assert_eq!((chained.x, chained.y), (serial.x, serial.y));
                assert_eq!(
                    (chained.from, chained.to),
                    (serial.from, serial.to),
                    "card {} {} moved between the chain and the stages",
                    chained.card,
                    chained.side,
                );
            }
        }
        assert_drawn_alike(&[&[2]], &[&[1], &[1]]);
        assert_drawn_alike(&[&[3]], &[&[1], &[1], &[1]]);
    }

    use crate::routing::Channels;
    use std::collections::BTreeMap;
    /// The layout the draw pass gives a rack in a 496 × 580 canvas: the rack's
    /// own `IN` card where [`in_x`] says it stands, the first stage one column
    /// right of it, and the line signals flow at 30 below the middle.
    fn frame(groups: &[Vec<GuiLane>]) -> Geometry {
        geometry(groups, 496.0, 580.0, 0.0, 0.0)
    }
    /// The stages carried along beside the layout, the way the draw pass
    /// keeps the lanes it laid out.
    fn flatten(groups: &[Vec<GuiLane>]) -> Vec<Vec<GuiLane>> {
        groups.to_vec()
    }
    /// A layout and the stages it was laid out from, which is everything
    /// [`width_marks`] asks for.
    fn placed(groups: &[Vec<GuiLane>]) -> (Geometry, Vec<Vec<GuiLane>>) {
        (frame(groups), flatten(groups))
    }
    /// One width conversion, as the engine wired it. A `to` of no card is the
    /// hand-off to the rack's `OUT` card; a `to` of an id no stage holds is a
    /// wire landing on a join ring, which is not a card and so has no place in
    /// the layout.
    fn conversion(
        id: u64,
        inputs: Channels,
        outputs: Channels,
        from: Option<u64>,
        to: Option<u64>,
    ) -> Junction {
        Junction {
            id: NodeId(id),
            inputs,
            outputs,
            from: from.map(NodeId),
            to: to.map(NodeId),
        }
    }
    /// A circle is only drawn where it was told it fits: its middle inside
    /// the stretch of wire its seat was offered, and the stretch not empty.
    fn fits_on_its_wire(mark: &WidthMark) -> bool {
        let [x, y] = mark.centre(&BTreeMap::new());
        let along = if mark.vertical { y } else { x };
        mark.lo <= mark.hi && along >= mark.lo && along <= mark.hi
    }
    #[test]
    fn the_band_clip_is_the_glass_the_canvas_draws_on() {
        // What the rack hands frost's clip stack is the band itself, in
        // the rectangle's centre-and-half form and as wide as the
        // window: the glass that shears the glyphs and discs is exactly
        // the glass every box answers to at the source.
        let (w, h) = (1200.0, 800.0);
        let band = Band {
            floor: apron_line(-h / 2.0 + FOOT, w),
            ceil: h / 2.0 - 90.0,
        };
        let (cx, cy, dx, dy) = band_clip(band, w);
        assert_eq!((cx, dx), (0.0, w / 2.0), "the strip spans the window");
        assert_eq!(cy + dy, band.ceil, "its top is the band's top");
        assert_eq!(cy - dy, band.floor, "and its foot the apron line");
    }

    #[test]
    fn the_canvas_band_culls_only_the_invisible() {
        // The clip's first rule: an object answers the band with the part
        // of itself still standing on the glass, and it leaves the drawing
        // - and the clicks - only when the glass hides all of it. Nothing
        // is ever culled that clipping would still show.
        let band = Band {
            floor: -50.0,
            ceil: 50.0,
        };
        assert!(band.sees(49.0, 1.0), "a line inside the glass is drawn");
        assert!(
            band.sees(49.5, 1.0),
            "a line half past the edge still stands on the glass, so it draws"
        );
        assert!(
            !band.sees(51.5, 1.0),
            "only what the glass hides whole is culled"
        );
        assert_eq!(
            band.span(-100.0, 100.0),
            Some((-50.0, 50.0)),
            "a riser across the whole glass is the band itself"
        );
        assert_eq!(
            band.span(40.0, 100.0),
            Some((40.0, 50.0)),
            "a riser past the top keeps only the stretch on the glass"
        );
        assert_eq!(band.span(60.0, 100.0), None, "and none is not drawn");
        assert_eq!(
            band.rect(40.0, 56.0),
            Some((17.0, 33.0)),
            "a card hanging off the foot is drawn as its surviving height"
        );
        assert_eq!(
            band.rect(200.0, 56.0),
            None,
            "a card wholly past the edge is gone from the drawing"
        );
    }

    #[test]
    fn a_card_hanging_off_the_foot_is_clipped_not_crossing() {
        // Clipped, not culled - and clipped against the meters, not across
        // them: the apron line stands the hint text's own clearance above
        // the master rails' row - the words that name them stand on that
        // line now, so the row has no label line left to keep off - and
        // `visible` answers from that line. A card poking a finger below it
        // is drawn and masked; a card wholly below it is gone, clicks and
        // all.
        let (top, bottom, w) = (200.0, -100.0, 1200.0);
        let slot = |y: f32| Slot {
            id: NodeId(1),
            x: 0.0,
            y,
        };
        let apron = apron_line(bottom, w);
        let fit = (w / 1000.0).clamp(0.45, 1.0);
        assert!(
            (apron - (bottom - FOOT + 28.0 * fit) - HINT_CLEAR).abs() < 0.01,
            "the apron keeps the hint text's clearance above the master rails' row"
        );
        assert!(
            visible(&slot(top - 56.0), top, bottom, w),
            "flush with the toolbar band is drawn"
        );
        assert!(
            visible(&slot(top + 10.0), top, bottom, w),
            "a card poking over the toolbar band keeps its face - the band cuts it, the cull does not"
        );
        assert!(
            !visible(&slot(top + 60.0), top, bottom, w),
            "a card wholly above the band is gone, clicks and its wires with it"
        );
        assert!(
            visible(&slot(apron - 40.0), top, bottom, w),
            "a card poking a finger below the apron is drawn, cut to the line"
        );
        assert!(
            !visible(&slot(apron - 80.0), top, bottom, w),
            "a card wholly below the apron - and behind its meters - is gone"
        );
    }

    #[test]
    fn the_master_rails_are_anchored_outward_and_their_channel_grows_inward() {
        // Word, air, rail off each border: each rail's outer end keeps its
        // margins whatever the window, the pair shares one half so it reads
        // on one scale, and the space between the rails - never the rails -
        // is what the wider window buys. Measured with stand-in word widths;
        // the drawing feeds in the font's own.
        let (in_w, out_w) = (18.0, 26.0);
        let mut channel = 0.0;
        for w in [480.0f32, 1000.0, 2000.0] {
            let fit = (w / 1000.0).clamp(0.45, 1.0);
            let (in_x, out_x, half) = master_rails(w, fit, in_w, out_w);
            assert!(
                (in_x - half + w / 2.0 - (METER_WORD_EDGE + in_w + METER_WORD_AIR)).abs() < 1e-3,
                "{w}: the input rail drifted off its border"
            );
            assert!(
                (w / 2.0 - (out_x + half) - (METER_WORD_EDGE + out_w + METER_WORD_AIR)).abs()
                    < 1e-3,
                "{w}: the output rail drifted off its border"
            );
            let next = out_x - half - (in_x + half);
            assert!(
                next > channel,
                "{w}: the channel between the rails did not grow with the window"
            );
            channel = next;
            assert!(
                half > 0.0 && next >= 24.0,
                "{w}: the rails crossed the glass"
            );
        }
    }

    #[test]
    fn dragging_the_canvas_walks_it_both_ways() {
        // The canvas' one trip, witnessed whole: a grab on empty glass
        // moves the rack sideways and up-and-down together - the wheel
        // lends neither hand anymore - and neither direction walks the
        // rack off the end of its own content.
        let (scroll, vertical) =
            canvas_drag([10.0, 0.0], [30.0, 25.0], (100.0, 10.0), (300.0, 80.0));
        assert_eq!(scroll, 80.0, "the rack follows the pointer sideways");
        assert_eq!(vertical, 35.0, "and with it up and down");
        let (scroll, vertical) =
            canvas_drag([0.0, 0.0], [900.0, 900.0], (100.0, 10.0), (300.0, 80.0));
        assert_eq!(
            (scroll, vertical),
            (0.0, 80.0),
            "up and right the trip stops where the rack's content stops"
        );
        let (scroll, vertical) =
            canvas_drag([0.0, 0.0], [-900.0, -900.0], (100.0, 10.0), (300.0, 80.0));
        assert_eq!(
            (scroll, vertical),
            (300.0, 0.0),
            "and so it does back down and left"
        );
    }

    #[test]
    fn the_wheel_finds_the_meter_under_its_pointer() {
        // One card between the rack's jacks. The wheel trims whatever
        // meter stands under it, so every face a meter draws has to be
        // the meter's own: the collapsed stub, the whole opened track,
        // and the corner readout even while the meter stands collapsed,
        // because the text belongs to the meter and not the other way
        // round — and each jack for the one stub it wears.
        // A wide window this time: the legacy `geometry` clips a jack whose
        // card hangs off the right edge, and at 496 px the `OUT` card does.
        let layout = geometry(&[spanning(&[&[1]])], 1800.0, 580.0, 0.0, 0.0);
        let closed = |_: u64, _: bool| false;
        let open = |_: u64, _: bool| true;
        let card = layout.slots[0];
        assert_eq!(
            meter_under(
                Some([wire_box_x(card.x, false), card.y]),
                &layout,
                1800.0,
                closed
            ),
            Some((card.id.0, false)),
            "the input stub is the card's input meter"
        );
        assert_eq!(
            meter_under(
                Some([wire_box_x(card.x, true), card.y]),
                &layout,
                1800.0,
                closed
            ),
            Some((card.id.0, true)),
            "the output stub is the card's output meter"
        );
        let [gx, gy] = gain_center(card.x, card.y, true);
        assert_eq!(
            meter_under(Some([gx, gy]), &layout, 1800.0, closed),
            Some((card.id.0, true)),
            "the corner readout answers a wheel even while collapsed"
        );
        // The track belongs to the meter only while the meter is opened:
        // a point high on a closed stub's line is empty glass.
        let high = [wire_box_x(card.x, true), card.y + STUB_TALL + 10.0];
        assert_eq!(
            meter_under(Some(high), &layout, 1800.0, closed),
            None,
            "a closed meter keeps only its stub"
        );
        assert_eq!(
            meter_under(Some(high), &layout, 1800.0, open),
            Some((card.id.0, true)),
            "an opened meter owns its whole track"
        );
        assert_eq!(
            meter_under(
                Some([wire_box_x(layout.output.x, false), layout.flow]),
                &layout,
                1800.0,
                closed
            ),
            Some((MASTER_WIRE_KEY, false)),
            "the OUT card's stub is the master meter"
        );
        assert_eq!(
            meter_under(
                Some([wire_box_x(layout.input.x, true), layout.flow]),
                &layout,
                1800.0,
                closed
            ),
            Some((INPUT_JACK.0, true)),
            "the IN card's stub is the capture meter"
        );
        assert_eq!(
            meter_under(Some([0.0, layout.flow + 200.0]), &layout, 1800.0, open),
            None,
            "empty glass is nobody's meter"
        );
    }
    #[test]
    fn a_split_at_the_head_of_the_chain_is_seated_on_the_wire_after_the_input_card() {
        // A mono device feeding a stereo card is mapped at the head of the
        // chain, and the only wire that conversion has to stand on is the
        // short one between the rack's own `IN` card and the card. The `IN`
        // card carries no stub box and is treated as though it did, so its
        // wire ends 103 px from the card's centre — exactly where the card's
        // own box faces it back. 42 px of drawn wire, 26 px more than a
        // circle and its click area need, which is why it sits dead centre.
        let (frame, stages) = placed(&[spanning(&[&[1]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                None,
                Some(1),
            )],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert_eq!((mark.inputs, mark.outputs), (1, 2));
        assert!(!mark.vertical, "this wire runs across the canvas");
        assert_eq!(mark.forward, 1.0, "the signal runs into the card");
        assert_eq!(mark.cross, frame.flow, "the card stands on the line");
        assert_eq!(mark.centre(&BTreeMap::new()), [169.0, 30.0]);
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn a_split_before_a_card_hanging_off_the_flow_line_is_seated_on_its_riser() {
        // A branch that hangs off the line signals flow at is fed by a riser
        // out of the trunk, and the conversion belongs on the riser: the
        // column it drops out of carries no card at this height, so nothing
        // crowds it. Its pins point along the riser, the way the signal does.
        let (frame, stages) = placed(&[spanning(&[&[1]]), spanning(&[&[3], &[5]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                Some(1),
                Some(5),
            )],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert!(mark.vertical);
        assert_eq!(
            mark.cross,
            junction_x(card_x(1), false),
            "the column it drops out of"
        );
        assert_eq!(
            mark.forward, -1.0,
            "this branch hangs below the line, so the signal runs down it"
        );
        // Down the riser from the line at 30 to the card's row at −40, shrunk
        // by the click area at both ends: a seat of −32 to 22, on −5.
        assert_eq!(mark.centre(&BTreeMap::new()), [mark.cross, -5.0]);
        assert_eq!(
            mark.along([7.0, 99.0]),
            99.0,
            "a drag reads the coordinate running along the wire"
        );
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn a_branch_lifted_into_the_join_ring_is_seated_on_its_riser() {
        // Before the ring gathers the branches, one that arrives narrower than
        // the others is lifted to their width on a riser of its own, in the
        // column the ring stands in. The signal travels that riser back down
        // to the ring, whichever side of the line the branch hangs on.
        let (frame, stages) = placed(&[spanning(&[&[1]]), spanning(&[&[3], &[5]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                Some(3),
                Some(4096),
            )],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert!(mark.vertical);
        assert_eq!(
            mark.cross,
            junction_x(card_x(1), true),
            "the column the ring stands in"
        );
        assert_eq!(mark.forward, -1.0, "the signal runs back down to the ring");
        // Up the riser from the card's row at 100 to the edge of the ring just
        // off the line, at 30 + 8.5 + 1: a seat of 47.5 to 92.
        assert_eq!(mark.centre(&BTreeMap::new()), [mark.cross, 69.75]);
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn a_join_onto_the_master_wire_beside_the_join_ring_gets_the_gutter_after_the_ring() {
        // The ring hands the joined trunk to the `OUT` card, and the gutter
        // between them is one column step of 288, less the 125 to the ring's
        // column, less 8.5 of ring, less the 103 to the face of the card's
        // stub box — 51.5. A circle and its click ring fit with 35.5 of slack,
        // centred on the stretch: it stands clear of both the ring and the
        // stub box it runs to.
        let (frame, stages) = placed(&[spanning(&[&[1], &[3]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Stereo,
                Channels::Mono,
                Some(3),
                None,
            )],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert_eq!((mark.inputs, mark.outputs), (2, 1));
        assert_eq!(mark.hi - mark.lo, 35.5, "51.5 of wire less 16 of circle");
        assert_eq!(mark.centre(&BTreeMap::new()), [card_x(0) + 159.25, 30.0]);
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn a_join_onto_the_master_wire_gets_the_gutter_before_the_output_card() {
        // The same join after a stage running no branches has a whole gutter
        // to itself: 288, less the 125 to the merge column, less the 103 to
        // the face of the card's stub box, is 60 — a circle rides it centred,
        // with 22 of wire showing on either side of its click ring.
        let (frame, stages) = placed(&[spanning(&[&[1]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Stereo,
                Channels::Mono,
                Some(1),
                None,
            )],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert_eq!((mark.inputs, mark.outputs), (2, 1));
        assert_eq!(mark.hi - mark.lo, 44.0, "60 of wire less 16 of circle");
        assert_eq!(mark.centre(&BTreeMap::new()), [card_x(0) + 155.0, 30.0]);
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn an_empty_rack_still_shows_the_box_it_needs_to_play_back() {
        // Mono in, stereo out, nothing in between: the engine still maps one
        // channel to two, and the circle stands in the open wire the two
        // endpoint cards share — the only wire there is to stand on.
        let (frame, stages) = placed(&[]);
        let marks = width_marks(
            &[conversion(9, Channels::Mono, Channels::Stereo, None, None)],
            &stages,
            &frame,
        );
        assert_eq!(marks.len(), 1, "{marks:?}");
        let mark = &marks[0];
        assert_eq!((mark.inputs, mark.outputs), (1, 2));
        assert_eq!(mark.centre(&BTreeMap::new()), [in_x() + 142.0, 30.0]);
        assert!(fits_on_its_wire(mark));
    }
    #[test]
    fn a_branch_already_on_the_flow_line_lets_the_join_ring_speak_for_it() {
        // The middle branch of a three-deep stage lies exactly on the line
        // signals flow at, so the riser that would lift it to the ring has no
        // length at all — and the 2.5 of wire its output run does have is
        // drawn under the ring. No seat, so no circle.
        let groups = [spanning(&[&[1]]), spanning(&[&[3], &[4], &[5]])];
        let frame = geometry(&groups, 496.0, 700.0, 0.0, 0.0);
        let stages = flatten(&groups);
        assert_eq!(
            stages[1][1].ids[0],
            NodeId(4),
            "the middle row is the one on the line"
        );
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                Some(4),
                Some(4096),
            )],
            &stages,
            &frame,
        );
        assert!(marks.is_empty(), "{marks:?}");
    }
    #[test]
    fn centre_branch_keeps_both_meter_targets_clear_of_the_junctions() {
        // Echo -> Dist -> Wah above Ecomplex above Tuner: the middle
        // card must retain its input AND its long output lead.
        let targets = wire_targets(&[&[3, 1, 1]]);
        let centre: Vec<_> = targets.iter().filter(|target| target.card == 3).collect();
        assert_eq!(centre.len(), 2);
        for target in centre {
            assert_eq!(target.y, 0.0);
            let stub = wire_box_x(target.x, target.side);
            assert!(stub - STUB_HALF > target.from.min(target.to));
            assert!(stub + STUB_HALF < target.from.max(target.to));
        }
        // Even an expanded meter's grab/peak line (half-width 4.5)
        // must stand clear of the ring, including on the flow line.
        let x = card_x(0);
        let gap = junction_x(x, true) - wire_box_x(x, true);
        assert!(gap > MIXER_RING + 4.5 + BREAK_GAP);
        assert!(junction_x(card_x(1), false) - junction_x(x, true) > 2.0 * MIXER_RING);
    }
    #[test]
    fn three_parallel_branches_are_each_seated_where_their_own_wire_runs() {
        // Three mono cards in parallel on a mono device: the engine splits the
        // trunk for each branch and lifts each branch again before the ring.
        // The two outer branches hang off the line and ride their risers, on
        // the split side and the merge side of the stage; the middle one is on
        // the line, so its split is seated in the gutter the trunk drops out
        // of, and its lift belongs to the ring.
        let groups = [spanning(&[&[1], &[2], &[3]])];
        let frame = geometry(&groups, 496.0, 700.0, 0.0, 0.0);
        let stages = flatten(&groups);
        let marks = width_marks(
            &[
                conversion(11, Channels::Mono, Channels::Stereo, None, Some(1)),
                conversion(12, Channels::Mono, Channels::Stereo, None, Some(2)),
                conversion(13, Channels::Mono, Channels::Stereo, None, Some(3)),
                conversion(14, Channels::Mono, Channels::Stereo, Some(1), Some(4096)),
                conversion(15, Channels::Mono, Channels::Stereo, Some(2), Some(4096)),
                conversion(16, Channels::Mono, Channels::Stereo, Some(3), Some(4096)),
            ],
            &stages,
            &frame,
        );
        for mark in &marks {
            assert!(fits_on_its_wire(mark), "{mark:?}");
        }
        // Five, because the branch on the line has no riser of its own.
        assert_eq!(marks.len(), 5, "{marks:?}");
        assert!(marks.iter().all(|mark| mark.id != NodeId(15)), "{marks:?}");
        let seated = |id: u64| {
            marks
                .iter()
                .find(|mark| mark.id == NodeId(id))
                .unwrap_or_else(|| panic!("{id}: {marks:?}"))
        };
        let split = junction_x(card_x(0), false);
        let merge = junction_x(card_x(0), true);
        for (id, forward) in [(11, 1.0), (13, -1.0)] {
            let mark = seated(id);
            assert!(mark.vertical, "{id} rides a riser");
            assert_eq!(mark.cross, split, "{id} rides the stage's split column");
            assert_eq!(mark.forward, forward, "{id} points with the signal");
        }
        for (id, forward) in [(14, -1.0), (16, 1.0)] {
            let mark = seated(id);
            assert!(mark.vertical, "{id} rides a riser");
            assert_eq!(mark.cross, merge, "{id} rides the ring's own column");
            assert_eq!(mark.forward, forward, "{id} points back at the ring");
        }
        let middle = seated(12);
        assert!(!middle.vertical, "the line runs across the canvas");
        assert_eq!(middle.cross, frame.flow);
        assert_eq!(
            middle.centre(&BTreeMap::new()),
            [in_x() + 133.0, frame.flow],
            "in the gutter, clear of both stub boxes and the split column"
        );
        // And no two circles are drawn on top of one another: several ride the
        // same column, but each a different row of its riser.
        for (left, right) in marks
            .iter()
            .enumerate()
            .flat_map(|(index, left)| marks[index + 1..].iter().map(move |right| (left, right)))
        {
            let [left_x, left_y] = left.centre(&BTreeMap::new());
            let [right_x, right_y] = right.centre(&BTreeMap::new());
            let apart = (left_x - right_x).abs() > 2.0 * MARK_RADIUS
                || (left_y - right_y).abs() > 2.0 * MARK_RADIUS;
            assert!(apart, "{left:?} and {right:?} overlap");
        }
    }
    #[test]
    fn dragging_a_circle_parks_it_on_its_wire_and_never_past_it() {
        // The offset a drag leaves behind is remembered per conversion and
        // clamped to the stretch its seat was offered, so a circle pulled off
        // the end of its wire stays on the wire — and the conversion itself
        // never moved, only its mark.
        let (frame, stages) = placed(&[spanning(&[&[1]])]);
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                None,
                Some(1),
            )],
            &stages,
            &frame,
        );
        let mark = marks.first().expect("the split has a seat").to_owned();
        let mut offsets = BTreeMap::new();
        offsets.insert(mark.id, -500.0);
        assert_eq!(mark.centre(&offsets), [mark.lo, mark.cross]);
        offsets.insert(mark.id, 500.0);
        assert_eq!(mark.centre(&offsets), [mark.hi, mark.cross]);
        // 42 of wire is 26 of slack, thirteen each way.
        offsets.insert(mark.id, 1.0);
        assert_eq!(mark.centre(&offsets), [170.0, 30.0]);
        offsets.insert(mark.id, -1.0);
        assert_eq!(mark.centre(&offsets), [168.0, 30.0]);
        // A conversion that went away takes its offset with it: nothing here
        // moves because of an id another graph handed out.
        let other = conversion(10, Channels::Mono, Channels::Stereo, None, Some(1));
        let moved = width_marks(&[other], &stages, &frame);
        assert_eq!(
            moved.first().map(|mark| mark.centre(&offsets)),
            Some([169.0, 30.0]),
            "a stranger's nudge moves nothing"
        );
    }
    /// A circle already seated, parked wherever its stretch puts it: the
    /// tests below are about the wire's lanes, not about finding the seat.
    fn circle(
        id: u64,
        inputs: usize,
        outputs: usize,
        cross: f32,
        lo: f32,
        hi: f32,
        vertical: bool,
    ) -> WidthMark {
        WidthMark {
            id: NodeId(id),
            inputs,
            outputs,
            cross,
            lo,
            hi,
            forward: 1.0,
            vertical,
        }
    }
    #[test]
    fn a_wire_steps_its_lanes_at_the_circle_standing_on_it() {
        // The rack's master wire out of a mono chain into a stereo device:
        // the operator asked to see a mono wire, a split, and a stereo wire
        // to the sink — so the wire carries one lane up to the circle and
        // two past it, and never two lanes that were stereo before they
        // were made stereo.
        let mark = circle(9, 1, 2, 30.0, 100.0, 200.0, false);
        assert_eq!(
            width_runs(0.0, 300.0, 2, 30.0, &[mark], &BTreeMap::new()),
            vec![(0.0, 150.0, 1), (150.0, 300.0, 2)],
            "one lane in, two out, cut at the circle's centre"
        );
        // The widths belong to the circle, not to the caller: asked for one
        // lane the whole way, the stretch past it still carries two.
        assert_eq!(
            width_runs(0.0, 300.0, 1, 30.0, &[mark], &BTreeMap::new()),
            vec![(0.0, 150.0, 1), (150.0, 300.0, 2)]
        );
    }
    #[test]
    fn only_a_circle_drawn_on_the_stretch_itself_cuts_it() {
        let mark = circle(9, 1, 2, 30.0, 100.0, 200.0, false);
        // Same height, but the stretch ends before the circle: nothing cuts.
        assert_eq!(
            width_runs(0.0, 120.0, 2, 30.0, &[mark], &BTreeMap::new()),
            vec![(0.0, 120.0, 2)]
        );
        // Same stretch, another row: the circle rides a different wire.
        assert_eq!(
            width_runs(0.0, 300.0, 2, 40.0, &[mark], &BTreeMap::new()),
            vec![(0.0, 300.0, 2)]
        );
        // A circle on a riser cuts nothing here: a column's lanes are the
        // riser's own affair.
        let riser = circle(9, 1, 2, 150.0, 0.0, 300.0, true);
        assert_eq!(
            width_runs(0.0, 300.0, 2, 30.0, &[riser], &BTreeMap::new()),
            vec![(0.0, 300.0, 2)]
        );
        // And a circle dragged along its wire cuts where it now stands.
        let mut offsets = BTreeMap::new();
        offsets.insert(mark.id, -20.0);
        assert_eq!(
            width_runs(0.0, 300.0, 2, 30.0, &[mark], &offsets),
            vec![(0.0, 130.0, 1), (130.0, 300.0, 2)]
        );
    }
    #[test]
    fn two_circles_on_one_wire_step_its_lanes_from_one_to_the_next() {
        // A wire lifted to stereo and folded back to mono on the same run
        // carries three widths, and each belongs between its own pair of
        // circles: the second takes in what the first made.
        let wide = circle(9, 1, 2, 30.0, 100.0, 200.0, false);
        let narrow = circle(8, 2, 1, 30.0, 210.0, 310.0, false);
        assert_eq!(
            width_runs(0.0, 400.0, 1, 30.0, &[narrow, wide], &BTreeMap::new()),
            vec![(0.0, 150.0, 1), (150.0, 260.0, 2), (260.0, 400.0, 1)],
            "the cuts follow the circles left to right, whatever order the marks came in"
        );
    }

    /// The jacks of a test rack: `IN` hands out `input` and no card stands on
    /// the canvas to hand out anything else. The geometry tests are about
    /// where a card lands; the width tests say what its wire carries.
    fn jacks(input: Channels) -> BTreeMap<NodeId, Channels> {
        hands_out(&[], input)
    }

    /// The jacks of the two-card test rack, wearing what the conversion seated
    /// between them says they hand out: `IN` and card 3 pass stereo along, card
    /// 1 hands out the mono the circle then makes stereo.
    fn card_jacks() -> BTreeMap<NodeId, Channels> {
        [
            (INPUT_JACK, Channels::Stereo),
            (NodeId(1), Channels::Mono),
            (NodeId(3), Channels::Stereo),
        ]
        .into_iter()
        .collect()
    }

    /// An empty rack: its one wire, and the one conversion the default route
    /// hands it. Every test here is about where on that wire a card may land,
    /// so the numbers are read off the layout rather than repeated by hand.
    fn empty_rack() -> (Geometry, Vec<WireRun>, Vec<WidthMark>) {
        let groups: Vec<Vec<GuiLane>> = Vec::new();
        let frame = geometry(&groups, 1040.0, 580.0, 0.0, 0.0);
        let runs = wire_runs(&groups, &frame, None, &jacks(Channels::Mono));
        let marks = width_marks(
            &[conversion(9, Channels::Mono, Channels::Stereo, None, None)],
            &groups,
            &frame,
        );
        (frame, runs, marks)
    }
    /// What an aim level with the empty rack's wire answers as: the rack's
    /// own wire, read as `target_at` reads it — landing before the master
    /// wire it ends at.
    fn the_racks_wire() -> Target {
        Target {
            scope: None,
            card: NodeId(MASTER_WIRE_KEY),
            side: Side::Left,
        }
    }
    /// An aim level with a wire, landing on the serial slot beside a card —
    /// exactly what hovering the wire, or that card's face on that side,
    /// answers as.
    fn beside(card: u64, side: Side) -> Target {
        Target {
            scope: None,
            card: NodeId(card),
            side,
        }
    }
    #[test]
    fn the_left_half_of_an_empty_wire_wants_what_the_wire_carries() {
        let (frame, runs, marks) = empty_rack();
        let run = runs[0];
        let offsets = BTreeMap::new();
        let at = marks[0].centre(&offsets)[0];
        let aimed = chain_split(
            &the_racks_wire(),
            Some([run.x0 + 20.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("the half before the circle is a landing of its own");
        // Left of the circle is upstream of the conversion: the card seated
        // there has to take what `IN` hands out, which is what the wire itself
        // carries into the circle.
        assert_eq!(aimed.0, Channels::Mono);
        assert!(
            aimed.1[0] > run.x0 && aimed.1[0] < at,
            "inside its own half"
        );
        assert_eq!(aimed.1[1], frame.flow, "level with the wire, as ever");
    }
    #[test]
    fn the_two_halves_of_an_empty_wire_are_two_landings_apart() {
        let (frame, runs, marks) = empty_rack();
        let run = runs[0];
        let offsets = BTreeMap::new();
        let at = marks[0].centre(&offsets)[0];
        let left = chain_split(
            &the_racks_wire(),
            Some([run.x0 + 20.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("the half before the circle");
        let right = chain_split(
            &the_racks_wire(),
            Some([run.x1 - 20.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("the half beyond it");
        // Right of the circle is downstream, where the wire carries what the
        // conversion made: an aim either side asks for a different card, and
        // says so by standing its bar on that side.
        assert_eq!((left.0, right.0), (Channels::Mono, Channels::Stereo));
        assert_ne!(left.1, right.1, "two aims, two bars");
        assert!(left.1[0] < at && right.1[0] > at);
        assert_eq!((left.1[1], right.1[1]), (frame.flow, frame.flow));
    }
    /// A wire with no circle on it carries one width from end to end, and an
    /// aim on it is a promise about that width. This rack's `IN` hands out
    /// mono, so a card aimed at its wire is asked to take mono: that is how a
    /// door that knows mono comes to wear it, instead of being refused for the
    /// very wire it was aimed at.
    #[test]
    fn a_wire_carrying_no_circle_still_carries_its_own_width() {
        let (frame, runs, marks) = empty_rack();
        let run = runs[0];
        let offsets = BTreeMap::new();
        assert_eq!(run.width, Some(Channels::Mono), "IN hands out mono");
        // A route whose widths already match hands the rack nothing to draw,
        // so its wire has no circle and no halves to tell apart: the landing
        // stays the single middle of the run it always was.
        let plain = chain_split(
            &the_racks_wire(),
            Some([run.x0 + 20.0, frame.flow]),
            &runs,
            &[],
            &offsets,
        )
        .expect("a wire with a width to name is an aim with a promise");
        assert_eq!(plain.0, Channels::Mono, "the width the wire carries");
        assert_eq!(
            plain.1,
            [(run.x0 + run.x1) / 2.0, frame.flow],
            "the middle of the run, as ever"
        );
        // A pointer that never settled over the rack is no aim, and neither is
        // one aimed at anybody else's wire.
        assert_eq!(
            chain_split(&the_racks_wire(), None, &runs, &marks, &offsets),
            None
        );
        let elsewhere = Target {
            scope: None,
            card: NodeId(1),
            side: Side::Left,
        };
        assert_eq!(
            chain_split(
                &elsewhere,
                Some([run.x0 + 20.0, frame.flow]),
                &runs,
                &marks,
                &offsets
            ),
            None
        );
    }
    #[test]
    fn a_circle_dragged_along_its_wire_takes_its_two_halves_with_it() {
        let (frame, runs, marks) = empty_rack();
        let run = runs[0];
        let mut offsets = BTreeMap::new();
        offsets.insert(marks[0].id, 60.0);
        let at = marks[0].centre(&offsets)[0];
        assert!(
            at > marks[0].centre(&BTreeMap::new())[0],
            "the nudge slid the circle along its wire"
        );
        for (from, want) in [
            (run.x0 + 4.0, Channels::Mono),
            (run.x1 - 4.0, Channels::Stereo),
        ] {
            let aimed = chain_split(
                &the_racks_wire(),
                Some([from, frame.flow]),
                &runs,
                &marks,
                &offsets,
            )
            .expect("a slid circle leaves both halves of the wire room to aim at");
            assert_eq!(aimed.0, want);
            assert!(
                aimed.1[0] > run.x0 && aimed.1[0] < run.x1,
                "still on the wire"
            );
            let its_own_half = if want == Channels::Mono {
                aimed.1[0] < at
            } else {
                aimed.1[0] > at
            };
            assert!(its_own_half, "and on its own side of the slid circle");
        }
    }
    /// The words a refused landing is answered with, which are the engine's
    /// own: `refuse` puts the card's name into the sentence the graph
    /// refused for. `wire` is the width the graph could not hand to the card
    /// and `wants` the width the card carries; swap the two and this says so.
    #[test]
    fn a_refused_landing_is_said_in_the_engines_own_words_about_the_aimed_wire() {
        use crate::runtime::WidthConflict;
        let refused = WidthConflict {
            card: NodeId(9),
            wire: Channels::Stereo,
            wants: Channels::Mono,
        };
        assert_eq!(
            refused.message(Some("Reverb")),
            "Reverb needs a mono input — the wire feeding it is stereo"
        );
        // A card whose name never arrived still gets a line nobody has to guess
        // the subject of.
        assert_eq!(
            refused.message(None).replace("This card", "Reverb"),
            refused.message(Some("Reverb"))
        );
    }

    /// One card on a rack whose route asks for more than `IN` carries: the
    /// graph gives birth to its conversion where the card's output meets the
    /// stereo `OUT`, so the circle stands on the tail wire — the same split,
    /// on the same rule, as any other wire's.
    fn one_card_with_a_widening_tail() -> (Geometry, Vec<WireRun>, Vec<WidthMark>) {
        let (frame, stages) = placed(&[spanning(&[&[1]])]);
        let runs = wire_runs(&stages, &frame, None, &jacks(Channels::Stereo));
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                Some(1),
                None,
            )],
            &stages,
            &frame,
        );
        (frame, runs, marks)
    }
    #[test]
    fn the_tail_wire_of_a_populated_chain_splits_like_any_other_wire() {
        let (frame, runs, marks) = one_card_with_a_widening_tail();
        let offsets = BTreeMap::new();
        let run = *runs
            .iter()
            .find(|run| run.card == NodeId(1))
            .expect("the wire from the card out to the master");
        let at = marks[0].centre(&offsets)[0];
        assert!(
            run.x0 < at && at < run.x1,
            "the circle stands on that wire, between its ends"
        );
        // The head wire and the tail wire are both in play now; the aim names
        // the tail one by its side of the card, and only the circle standing
        // on that wire cuts it.
        let left = chain_split(
            &beside(1, Side::Right),
            Some([run.x0 + 2.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("between the card and its conversion is a landing");
        let right = chain_split(
            &beside(1, Side::Right),
            Some([run.x1 - 2.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("between the conversion and the `OUT` is a landing");
        assert_eq!((left.0, right.0), (Channels::Mono, Channels::Stereo));
        assert!(left.1[0] < at && right.1[0] > at, "each bar in its half");
    }
    #[test]
    fn the_head_wire_of_a_populated_chain_splits_like_any_other_wire() {
        // The mirror image, with the circle born at the head instead of the
        // tail: the head wire splits on the same rule, answering to an aim
        // that lands before the card.
        let (frame, stages) = placed(&[spanning(&[&[1]])]);
        let runs = wire_runs(&stages, &frame, None, &jacks(Channels::Stereo));
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                None,
                Some(1),
            )],
            &stages,
            &frame,
        );
        let offsets = BTreeMap::new();
        let run = *runs
            .iter()
            .find(|run| run.card == INPUT_JACK)
            .expect("the wire from the `IN` jack to the card");
        let at = marks[0].centre(&offsets)[0];
        assert!(run.x0 < at && at < run.x1);
        let left = chain_split(
            &beside(1, Side::Left),
            Some([run.x0 + 2.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("the half the `IN` jack feeds");
        let right = chain_split(
            &beside(1, Side::Left),
            Some([run.x1 - 2.0, frame.flow]),
            &runs,
            &marks,
            &offsets,
        )
        .expect("the half the conversion hands to the card");
        assert_eq!((left.0, right.0), (Channels::Mono, Channels::Stereo));
        assert!(left.1[0] < at && right.1[0] > at);
    }
    #[test]
    fn a_wire_between_two_cards_splits_and_its_neighbours_do_not() {
        // The circle stands on the wire between card 1 and card 3. The aim
        // may name that wire from either end — after card 1 or before card
        // 3 — and finds the same two halves; the head and tail wires, which
        // carry no circle, keep the single landing they always had and report
        // the one width each really has.
        let (frame, stages) = placed(&[spanning(&[&[1, 3]])]);
        let runs = wire_runs(&stages, &frame, None, &card_jacks());
        let marks = width_marks(
            &[conversion(
                9,
                Channels::Mono,
                Channels::Stereo,
                Some(1),
                Some(3),
            )],
            &stages,
            &frame,
        );
        let offsets = BTreeMap::new();
        let run = *runs
            .iter()
            .find(|run| run.card == NodeId(1) && run.to == NodeId(3))
            .expect("the wire between the two cards");
        let at = marks[0].centre(&offsets)[0];
        assert!(run.x0 < at && at < run.x1, "seated between the cards");
        for target in [beside(1, Side::Right), beside(3, Side::Left)] {
            let aimed = chain_split(
                &target,
                Some([run.x0 + 2.0, frame.flow]),
                &runs,
                &marks,
                &offsets,
            );
            assert_eq!(
                aimed.map(|(want, _)| want),
                Some(Channels::Mono),
                "the wire before the circle, aimed from {:?}",
                target.side
            );
        }
        // The head wire carries no circle, so it carries one width end to end
        // and an aim on it promises that width: what the rack's `IN` hands out.
        assert_eq!(
            chain_split(
                &beside(1, Side::Left),
                Some([frame.input.x + CARD_WIDTH / 2.0 + 2.0, frame.flow]),
                &runs,
                &marks,
                &offsets,
            )
            .map(|(want, _)| want),
            Some(Channels::Stereo),
            "the head wire carries what `IN` hands out"
        );
        // And so does the tail: what the last card hands out is what the wire
        // into `OUT` offers the card aimed at it.
        assert_eq!(
            chain_split(
                &beside(3, Side::Right),
                Some([run.x1 + 20.0, frame.flow]),
                &runs,
                &marks,
                &offsets,
            )
            .map(|(want, _)| want),
            Some(Channels::Stereo),
            "the tail wire carries what card 3 hands out"
        );
    }
}

#[cfg(test)]
mod bypass_tests {
    use super::*;
    #[test]
    fn bypass_wires_stay_outside_the_card_and_leads_end_at_the_minimised_meters() {
        let (x, y) = (200.0, 100.0);
        let path = bypass_path(x, y, 12.0);
        assert_eq!(path[0], [wire_box_x(x, false), y]);
        assert_eq!(path[3], [wire_box_x(x, true), y]);
        for pair in path.windows(2) {
            if pair[0][1] == pair[1][1] {
                assert!(pair[0][1] > y + TRACK_HALF);
            } else {
                assert!((pair[0][0] - x).abs() > CARD_WIDTH / 2.0);
            }
        }
        let tight = bypass_path(x, y, 2.0);
        assert!(
            tight[1][1] > y + TRACK_HALF && tight[1][1] < y + 116.0 - TRACK_HALF,
            "the bypass must also fit between densely stacked parallel cards"
        );
        for side in [false, true] {
            let (start, end) = card_lead(x, side, junction_x(x, false), junction_x(x, true), true);
            if side {
                assert_eq!(start, wire_box_x(x, true));
            } else {
                assert_eq!(end, wire_box_x(x, false));
            }
            let bx = wire_box_x(x, side);
            assert!(meter_hit(Some([bx, y]), x, y, side, false));
            assert!(!meter_hit(Some([bx, y + 35.0]), x, y, side, false));
            assert!(meter_hit(Some([bx, y + 35.0]), x, y, side, true));
        }
    }
}

#[cfg(test)]
mod gain_double_click_tests {
    use super::GainClick;
    use std::time::{Duration, Instant};
    #[test]
    fn only_two_quick_presses_on_the_same_value_reset_and_a_third_starts_over() {
        let mut clicks = GainClick::default();
        let now = Instant::now();
        let target = Some((7, false));
        assert_eq!(clicks.press(target, now), None);
        assert_eq!(
            clicks.press(target, now + Duration::from_millis(150)),
            target
        );
        assert_eq!(clicks.press(target, now + Duration::from_millis(220)), None);
        assert_eq!(
            clicks.press(Some((7, true)), now + Duration::from_millis(250)),
            None
        );
        assert_eq!(
            clicks.press(Some((9, true)), now + Duration::from_millis(280)),
            None
        );
        assert_eq!(
            clicks.press(Some((9, true)), now + Duration::from_millis(700)),
            None
        );
        assert_eq!(clicks.press(None, now + Duration::from_millis(710)), None);
        assert_eq!(
            clicks.press(Some((9, true)), now + Duration::from_millis(720)),
            None
        );
        assert_eq!(
            clicks.press(Some((9, true)), now + Duration::from_millis(800)),
            Some((9, true))
        );
    }
}

#[cfg(test)]
mod card_page_tests {
    use super::{PageScope, card_page_scope};

    /// An endpoint card opens its own half of the device page, until the
    /// platform's transport is one driver carrying both directions on one
    /// clock — there a half answers for a stream nobody chose on its own, so
    /// both cards open the whole page. The rack passes `cfg!(windows)` for
    /// the second argument; the rule is tested both ways, so it holds on the
    /// machine that is not Windows too.
    #[test]
    fn a_card_opens_its_own_side_until_one_driver_carries_both_directions() {
        assert_eq!(card_page_scope(PageScope::Input, false), PageScope::Input);
        assert_eq!(card_page_scope(PageScope::Output, false), PageScope::Output);
        for side in [PageScope::Input, PageScope::Output] {
            assert_eq!(card_page_scope(side, true), PageScope::All);
        }
    }
}

#[cfg(test)]
mod settings_page_tests {
    use super::{Runtime, extra_rows};
    use crate::{Settings, Width, width_of, width_text};

    /// The rows a rack puts under the audio block, and who may be asked for what.
    ///
    /// The gate belongs on every page: a meter stub's colour is the rack's own
    /// picture, whoever is carrying its audio. The two widths belong on a hosted
    /// page and on no other, which is a rule this rack had no mouth for until now.
    /// `Route::of_hosted` is the one place the two fields are read, so a rack that
    /// opened devices had both ends answered by the machine twice over — one capture
    /// channel is a fact about a capture device — and a rack inside a host had them
    /// answered by nobody at all. With no row to ask, the rack in the host was a
    /// mono-in, stereo-out rack by rule, its ends writable only by somebody
    /// remembering to edit a file.
    #[test]
    fn a_hosted_page_offers_the_two_ends_and_a_page_with_a_device_does_not() {
        let rack = Runtime::hosted(Settings::default());
        let rows = |hosted: bool| -> Vec<(String, Option<String>)> {
            extra_rows(&rack, hosted)
                .into_iter()
                .map(|row| (row.label, row.current))
                .collect()
        };
        assert_eq!(
            rows(false),
            [("Meter gate (dB)".to_string(), None)],
            "no row on a rack that owns a device asks it to re-choose an end"
        );
        assert_eq!(
            rows(true),
            [
                ("Meter gate (dB)".to_string(), None),
                ("Capture width".to_string(), None),
                ("Playback width".to_string(), None),
            ],
            "and the hosted page asks, with both ends unspoken: a rack that never \
             chose is wired one channel in and two out, and the row says that rather \
             than writing a width into a document that never named one"
        );
        // The row's own words: the default entry is the unspoken state, and the two
        // others are the words a hand-edited file can hold, so the page and the file
        // are one door rather than two that can fall out of step.
        let capture = &extra_rows(&rack, true)[1];
        assert_eq!(capture.default, "Default");
        assert_eq!(
            capture
                .options
                .iter()
                .map(|(_, raw)| raw.as_str())
                .collect::<Vec<_>>(),
            ["Default", "Mono", "Stereo"]
        );
        for (word, width) in [("Mono", Some(Width::Mono)), ("Stereo", Some(Width::Stereo))] {
            assert_eq!(width_of(word), width);
            assert_eq!(
                width.map(width_text).map(str::to_string),
                Some(word.to_string())
            );
        }
        assert_eq!(
            width_of("Default"),
            None,
            "the row's default is not a width"
        );
        assert_eq!(
            width_of("octopus"),
            None,
            "nor is a word this rack has never used, which is the honest answer \
             rather than a guess at a channel count"
        );
    }
}
