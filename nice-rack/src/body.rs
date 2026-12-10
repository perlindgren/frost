//! The rack as somebody else's plugin.
//!
//! Everything else in this crate is a rack that owns its own transport: it asks
//! for devices, it opens them on a thread of its own, and its clock is the
//! driver's. This file is the other arrangement — [`Clock::Hosted`][crate::runtime]
//! in the runtime's words — where a host hands the rack its blocks and the rack
//! has no devices to ask for anything.
//!
//! Three things follow from that, and they are the whole of what this file does.
//!
//! **The caller's block is the clock.** `process` drives the chain over the
//! frames it was handed and nothing else: no stream, no rate of its own, no
//! thread. The chain itself is not here — the runtime built it and put it on a
//! [door][`GraphHandle`] this body made once, at instantiation, and cloned for
//! the audio thread. That clone is why the door outlives every chain: a host
//! cannot be handed a new one each time the operator drops a card, so what comes
//! and goes is what stands behind it, and an empty door answers as silence, which
//! is what a rack between chains has always sounded like.
//!
//! **The rack stays on one thread.** A live plugin instance belongs to the thread
//! that made it, and the rack's chains are made of nothing else: they are built
//! there, their plugins are serviced there, and their instances die there. For the
//! standalone that is the window's thread; here it is whatever thread the host
//! calls itself the main thread, which is where [`Main`] was made and where every
//! call in this file except `process` arrives. `process` is the one call that does
//! not, and it touches only the door and this file's own atomics — a chain's own
//! handover is a lock held for one block from either side, which is the same
//! arrangement a driver's callback has always had with a graphed rack.
//!
//! **Somebody has to pump, and it is not the audio thread.** Building a chain,
//! servicing the plugins inside it and answering a stop is main-thread work, and
//! a rack with no window has no frame loop to do it in. So the body asks: each
//! block it leaves a mark saying the rack has business to attend to and asks the
//! host to come back to the main thread, and the host's answer is where
//! [`Runtime::tick`] runs. With no audio and no editor open there is no pump — a
//! host that neither plays nor shows anything has no chain to be disappointed in.
//! An open panel is the second heartbeat, and for a rack whose transport is
//! standing still it is the only one: its frames run the same `tick`, which is
//! where a stopped rack finishes a chain it was asked to build.
//!
//! The document a host keeps for an instance is the rack's own picture, written in
//! the one tongue the preset file and the settings record speak: whatever the
//! operator set with the mouse is in there, and it comes back through the same
//! doors a preset is worn through. What a card's plugin was doing at the time comes
//! back with it, because the byte-states are in the picture too.
//!
//! The panel is the rack's own canvas — the same `RackUi` an operator drags cables
//! in on the desktop, standing on the [`Main`] this file made instead of owning a
//! runtime of its own, which is the one thing that used to put a panel outside this
//! file. [`RackWindow`] is what the caller and this rack say to each other about
//! size and scale, because a panel in a host is drawn inside a window somebody
//! else owns; and that is why the rack's status sentence moves onto the canvas here
//! rather than into a caption, which is not ours to write on. See
//! [`crate::gui::RackUi::hosted`].
//!
//! One thing the desktop rack does, this panel does not: a card's own editor
//! window has no handle of ours to hang from and no idle beat to service it, so a
//! click on a card opens the parameter overlay instead and says why. A file drop
//! does reach this panel, by a different road: the caller owns the window, so
//! baseview parses the OS drag and asks whether the file is wanted, and the rack
//! then hears the same [`crate::gui::RackUi::file_dropped`] its own loop would
//! have called. It is told the drag's position instead of querying a window it
//! does not own, which is the one difference about where a dropped card lands.
//! Everything else the canvas does — cables, trims, breaks, bypasses, pauses, the
//! meter gate, the two ends, undo, A/B — it does here too, and every one of those
//! edits reaches the state the host saves through `Runtime::host`.

use crate::{
    Settings,
    runtime::{self, Runtime},
};
use nice_clap_host::Entry;
use nice_common::audio_io::GraphHandle;
use nice_plug::context::gui::GuiContext;
use nice_plug::params::InternalParamMut;
use nice_plug::prelude::*;
use std::{
    cell::RefCell,
    num::NonZeroU32,
    path::Path,
    rc::Rc,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, ThreadId},
};

/// The rack's business, and the one thread it belongs to.
///
/// The rack holds other plugins' live instances, and those belong to the thread
/// that made them: not as a preference but as an ABI rule, which is why
/// [`nice_clap_host::LiveSession`] is not `Send` and neither is
/// [`Runtime`]. A host, though, has to be able to move the struct it was handed —
/// that is what `Plugin: Send` asks. This type is where the two facts are
/// reconciled, and what it promises is the rack's own discipline stated out loud:
/// the business is *built, used and dropped* on one thread, and the parts that
/// have to cross to the audio thread are not in here at all — they are the door
/// and the atomics, both of which are `Send` and `Sync` on their own.
///
/// The promise is enforced rather than assumed: [`Main::hold`] is the only way out
/// of this type, and it declines on a thread it did not make this on. A clone of
/// the same handle can be given to an editor or captured by a task, and every one
/// of them answers to the same thread — the one the host instantiated this on,
/// which nice-plug itself records as the main thread and asserts against.
pub(crate) struct Main {
    made_on: ThreadId,
    rack: Rc<RefCell<Runtime>>,
}
#[allow(unsafe_code)] // SAFETY: this is the rack's own threading discipline, above:
// one thread owns the value for its whole life, and `hold` is the only door into it
// and refuses every other thread. What `Send` buys here is that a host may move the
// plugin struct it was handed; moving a value nobody can read from the destination
// hands it nothing. Dropping it is the one act `hold` cannot gate, and CLAP puts
// `destroy` — nice-plug's last reference, asserted to be the only one — on the same
// main thread as instantiation, which is the same assumption nice-plug's own
// `main_thread_id` makes. A host that broke that promise would leak nothing and
// crash nothing here; it would break the same promise for every plugin it hosts.
unsafe impl Send for Main {}
#[allow(unsafe_code)] // SAFETY: `Sync` is about what a *shared* `&Main` can do, and from
// a shared handle there is exactly one thing to do — open `frame` or `hold` — and both
// compare the calling thread against the thread this rack was made on and decline rather
// than reach in. So a thread handed a shared handle gets a `None`, not somebody else's
// cards. The same ground `Send` above stands on, which is why the two are stated here
// together: what the two traits let a host do is move and share a handle, and neither
// act gets any closer to the plugins inside than a `None` does.
unsafe impl Sync for Main {}

impl Clone for Main {
    /// Another handle on the same rack, answering to the same thread.
    fn clone(&self) -> Self {
        Self {
            made_on: self.made_on,
            rack: self.rack.clone(),
        }
    }
}

impl Main {
    pub(crate) fn new(runtime: Runtime) -> Self {
        Self {
            made_on: thread::current().id(),
            rack: Rc::new(RefCell::new(runtime)),
        }
    }
    /// The rack, for as long as `look` runs, or `None` when this is not the thread
    /// the rack belongs to. Every caller of this is a lifecycle call or a main-thread
    /// callback; the one nice-plug call that is neither — `process` — never asks, and
    /// if it did it would get `None` rather than a plugin instance on the wrong
    /// thread. A rack that answers `None` at a lifecycle call says so in the words
    /// that call already has for refusing.
    pub(crate) fn hold<R>(&self, look: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
        if thread::current().id() != self.made_on {
            return None;
        }
        // Two handles, one rack: the borrow is taken for the length of `look` alone,
        // and nothing in this crate calls back into the host from inside it, so two
        // live borrows would mean this file had grown a nest it never advertised.
        // Declining that is worth more than the panic would be worth to whoever has
        // to find it in a host's log.
        let mut rack = self.rack.try_borrow_mut().ok()?;
        Some(look(&mut rack))
    }
    /// The rack, for a whole frame, or `None` if it is not this thread's or somebody
    /// else is already inside it.
    ///
    /// This is the canvas's door rather than [`Main::hold`]'s closure, because a frame
    /// is not one look: it walks the cards, paints the wires, reads a meter and maybe
    /// wears a preset, and all of that has to see one rack rather than re-acquire it
    /// forty times. What is bought is that the borrow is *checked* rather than assumed,
    /// in both directions. A frame that cannot have the rack skips its drawing and asks
    /// for another frame; a lifecycle call that arrives during a frame declines with the
    /// sentence it already has for refusing. Neither can panic, which is the difference
    /// between this and a `borrow_mut()` — and a panic here would land on the thread a
    /// host was calling from, not on one this rack made.
    ///
    /// The two doors cannot both be open in the flow this crate controls: the host's
    /// calls and the window's frames are both main-thread work, so they take turns on
    /// one thread, and a declined frame means either a re-entrant host or a frame
    /// started from inside a lifecycle call. Both are the host's arrangement, and the
    /// rack's answer to an arrangement it cannot serve is to say so and wait for the
    /// next beat — a slower rack, which is the most a guest is allowed to be.
    pub(crate) fn frame(&self) -> Option<std::cell::RefMut<'_, Runtime>> {
        if thread::current().id() != self.made_on {
            return None;
        }
        self.rack.try_borrow_mut().ok()
    }
}

/// The parameters a host can see, which for a rack is not many: every control the
/// rack has lives on its canvas, where it has to say what it is wired to, and none
/// of them is a number a host could automate without meaning. What a host does get
/// is the rack's own document, and the name it is wearing — plus three numbers that
/// answer to [`PUBLISHED_IN_WIDTH`], [`PUBLISHED_OUT_WIDTH`] and
/// [`PUBLISHED_REVISION`], which are not controls either but the rack's own truth
/// said out loud: the widths its operator chose and the age of its picture, so that
/// a holder — an outer rack, or a DAW that bothers to look — can hear what changed
/// without opening the document to read it.
#[derive(Params)]
pub struct RackParams {
    /// The rack's whole picture — its cards, their routing and byte-states, its
    /// trims, breaks, bypasses, pauses, its gate, its two ends — as RON.
    ///
    /// It is a persistent field rather than a parameter because it is not
    /// automation: no host turns it, and it is not something a panel draws a knob
    /// for. It is the reason a rack that was saved with three plugins, the second
    /// one's tone knob where the operator left it, and a cable pulled out of the
    /// third, comes back that way in a session ten months later — and the same
    /// text the preset file and the settings record hold, so there is one picture
    /// of a rack rather than one per road it travels by.
    #[persist = "document"]
    pub document: RwLock<String>,
    /// The preset the rack is wearing, for the host's own preset list and caption.
    /// The family's rule applies to it as it does everywhere else: it changes at a
    /// save or a load and at nothing else, so an edit never renames a rack.
    #[persist = "current_preset"]
    pub current_preset: RwLock<Option<String>>,
    /// The width of the `IN` jack, said the way the jack's row says it: 0 for
    /// mono, 1 for stereo. That spelling is not shorthand — nice-plug's wire
    /// answers a stepped parameter as its position along its integer range, so a
    /// `0..=1` range answers the plain number itself, and a host reading
    /// `get_value` reads the width. Hidden and non-automatable: the outer rack
    /// reads this, and nobody turns it.
    #[id = "in_width"]
    pub published_in: IntParam,
    /// The width of the `OUT` jack. See [`RackParams::published_in`].
    #[id = "out_width"]
    pub published_out: IntParam,
    /// A number that moves whenever the document moves, and at nothing else. The
    /// widths above only speak when a width changes; this speaks for every other
    /// edit a document can hold, so a holder that is keeping this instance's bytes
    /// knows when the copy it kept has gone stale. It wraps at the far end rather
    /// than saturating: any move is news, and the exact count is nobody's business.
    #[id = "revision"]
    pub published_revision: IntParam,
}

/// The highest revision the published number reaches before wrapping. A bounded
/// range stays exact through CLAP's f32 normalisation — the same arithmetic
/// `nice-nam`'s asset revision chose for the same reason.
const REVISION_MAX: i32 = 65_535;

impl Default for RackParams {
    fn default() -> Self {
        let width = |name: &'static str| {
            IntParam::new(name, 0, IntRange::Linear { min: 0, max: 1 })
                .hide()
                .non_automatable()
        };
        Self {
            document: RwLock::new(String::new()),
            current_preset: RwLock::new(None),
            published_in: width(crate::PUBLISHED_IN_WIDTH),
            published_out: width(crate::PUBLISHED_OUT_WIDTH),
            published_revision: IntParam::new(
                crate::PUBLISHED_REVISION,
                0,
                IntRange::Linear {
                    min: 0,
                    max: REVISION_MAX,
                },
            )
            .hide()
            .non_automatable(),
        }
    }
}

impl RackParams {
    /// Write down what the rack is, at the moment the host might ask, and say it
    /// out loud if the writing was news. Called after every step that could change
    /// the answer, because a host saves at its own convenience and a state that was
    /// a chain behind the sound is a state that silently undoes an edit.
    ///
    /// `publisher` is the host's own `GuiContext`, while a panel is open: with it,
    /// the published numbers also reach the host as parameter events, which marks
    /// this instance changed and brings its state back into the host's saving.
    /// Without one the numbers still move — a holder that asks gets the truth — but
    /// nothing rings the host's bell, which is the one thing about this channel
    /// that needs a window.
    fn remember(&self, rack: &Runtime, publisher: Option<&GuiContext>) {
        let picture = rack.document_preferences();
        if self.remember_picture(&picture) {
            self.publish(&picture, publisher);
        }
    }
    /// Write down a picture the rack has just handed over, which is the same act seen
    /// from the other side of [`Runtime::host`]: the rack does not know who is keeping
    /// it, and this mirror does not know who wrote the picture. Answers whether the
    /// picture said anything the last one did not.
    fn remember_picture(&self, picture: &crate::RackPreferences) -> bool {
        let text = ron::to_string(picture).unwrap_or_default();
        let mut changed = false;
        if let Ok(mut document) = self.document.write() {
            changed = *document != text;
            if changed {
                *document = text;
            }
        }
        if let Ok(mut preset) = self.current_preset.write() {
            *preset = picture.current_preset.clone();
        }
        changed
    }
    /// Say the picture out loud: the two widths and a turn of the revision.
    ///
    /// The values move whether or not anybody is listening, because the outer rack
    /// reads them with an ordinary query on its own beat and a query deserves the
    /// truth even in a session where the rack's panel was never opened. The event
    /// push below is only what a listening host additionally gets.
    ///
    /// The one `unsafe` this crate allows outside a test: nice-plug exposes no safe
    /// writer for a parameter value — its sanctioned door is `GuiContext`, which
    /// only exists once a panel has opened — and a rack that could say its widths
    /// only after the operator opened it would be saying yesterday's widths until
    /// then. The write below is the same write the wrapper itself performs when a
    /// host writes a parameter or a state is restored.
    #[allow(unsafe_code)]
    fn publish(&self, picture: &crate::RackPreferences, publisher: Option<&GuiContext>) {
        let (input, output) = picture.ends();
        // Published as the jack's row says it: 0 mono, 1 stereo — the parameter's
        // plain position, which the wire answers untouched for a zero-based range,
        // so a host reading `get_value` reads the width.
        let width = |w: crate::Width| w.channels().count() as i32 - 1;
        let (in_width, out_width) = (width(input), width(output));
        let mut widths_changed = false;
        for (param, value) in [
            (&self.published_in, in_width),
            (&self.published_out, out_width),
        ] {
            if param.value() != value {
                // SAFETY: this is the same write nice-plug's own wrapper makes on a
                // parameter when a host writes one or a state is restored — an
                // in-range plain value, from the host's main thread, to a parameter
                // this struct made and owns. Non-automatable and hidden means no
                // lane and no host control races this value; the only writer beside
                // here is a host ignoring the flags, and the next edit re-states the
                // rack's own answer. The interface carries its `internal` name
                // because the sanctioned door, `param_setter`, deliberately routes
                // through the host first — but a rack whose caller is its own holder
                // publishing its widths is not hiding a change from anybody who can
                // read the number, and it must be publishable in the sessions where
                // no `GuiContext` was ever made.
                unsafe { param._internal_set_plain_value(value) };
                widths_changed = true;
            }
        }
        let revision = {
            let last = self.published_revision.value();
            if last >= REVISION_MAX { 0 } else { last + 1 }
        };
        // SAFETY: as above — the same write, the same thread, an in-range value.
        unsafe { self.published_revision._internal_set_plain_value(revision) };
        if let Some(context) = publisher {
            let setter = context.param_setter();
            if widths_changed {
                setter.begin_set_parameter(&self.published_in);
                setter.set_parameter(&self.published_in, in_width);
                setter.end_set_parameter(&self.published_in);
                setter.begin_set_parameter(&self.published_out);
                setter.set_parameter(&self.published_out, out_width);
                setter.end_set_parameter(&self.published_out);
            }
            setter.begin_set_parameter(&self.published_revision);
            setter.set_parameter(&self.published_revision, revision);
            setter.end_set_parameter(&self.published_revision);
        }
    }
    /// What the host kept for this instance, if it kept anything. An empty string is
    /// a rack nobody has saved, which is the same thing as no state at all.
    fn document(&self) -> String {
        self.document
            .read()
            .map(|document| document.clone())
            .unwrap_or_default()
    }
}

/// The rack, wearing a plugin's face.
pub struct RackPlugin {
    params: Arc<RackParams>,
    /// The door this instance made, and the only thing its caller's thread ever
    /// touches. Cloned into the runtime at [`Runtime::hosted_on`], cloned into the
    /// main-thread task below: every clone opens the same slot, and a chain swapped
    /// on one thread is the chain the next block runs.
    line: GraphHandle,
    /// The rack itself, on the thread that made it.
    rack: Main,
    /// What the caller was told about this instance's panel, and what it answered.
    /// One per instance rather than one per opening, so a host that closes a panel and
    /// opens it again two minutes later gets the rectangle it gave the first time,
    /// which is the size the operator left.
    window: Arc<RackWindow>,
    /// A pump asked for and not yet served, so a host that calls forty times a
    /// second is asked to come back to the main thread once per pump rather than
    /// forty times, and the rack's news is not overwritten before the first
    /// listener hears it.
    pumping: Arc<AtomicBool>,
    /// The host's `GuiContext`, taken from the first panel this instance opens and
    /// kept. It is the door the published numbers are announced *through* — the one
    /// road that rings the host's bell and marks this instance worth saving — and
    /// it stays open after the panel closes because the context belongs to the
    /// instance, not to the window: `Nice NAM` keeps its own revision door open on
    /// exactly this reasoning. With no panel ever opened there is no announcement,
    /// and the published numbers move quietly: a holder that asks still gets the
    /// truth, only never a knock.
    publisher: Arc<std::sync::Mutex<Option<GuiContext>>>,
    /// Whether this instance is inside the caller's audio call, which is the first
    /// question the pump asks before it works.
    ///
    /// A host's main thread and its audio thread are normally different threads, and a
    /// pump asked for from a block is served on the former. But a request to come back
    /// to the main thread has only one possible meaning on a host that plays its blocks
    /// from the very thread that made this plugin: *here, now*. nice-plug is right to
    /// answer it that way, and a rack that accepted the answer literally would do its
    /// serialising and its card-servicing inside the call that carries its own sound.
    /// So the pump looks here first: in the middle of a block there is no pump, the
    /// mark goes back down, and the rack asks again next block. A host that only ever
    /// plays from its main thread therefore gets an audible rack whose errands wait for
    /// a beat of their own — a slower rack, which is the most a guest is allowed to be.
    playing: Arc<AtomicBool>,
}

impl Default for RackPlugin {
    /// A rack with no cards, which is a straight wire, at the rate a rack with no
    /// caller-named rate is built at. The host's `activate` names the rate and hands
    /// over whatever document the session kept, and both of those are edits.
    fn default() -> Self {
        let line = GraphHandle::borrowed();
        let params: Arc<RackParams> = Arc::default();
        let publisher: Arc<std::sync::Mutex<Option<GuiContext>>> = Arc::default();
        let mut runtime = Runtime::hosted_on(Settings::default(), line.clone());
        // A rack knows what it is from the moment it is made, so its picture is
        // written down before anybody asks for it. The alternative is a state that
        // starts as an empty string and only becomes the rack's own picture after the
        // first block has been played — and a host that saves an instance the operator
        // added and never looked at would be keeping nothing, which is how a session
        // loses a rack the operator had every right to expect in it.
        params.remember(&runtime, None);
        // Every later edit leaves by this door. The canvas is not here — it is a
        // window the operator may never open — but every change it makes goes out of
        // `Runtime::persist_document`, and this is that moment's other mouth: without
        // it, an operator's edit on a rack's panel inside a host would live in the
        // running rack and be gone from the session the host saves. A rack that owns
        // its record leaves the door shut (`gui::run` never sets it) and writes its
        // file, as it has always done. An edit that said anything new is also said
        // out loud, through the publisher door if a panel has opened one.
        let mirror = {
            let params = Arc::clone(&params);
            let publisher = Arc::clone(&publisher);
            Arc::new(move |picture: &crate::RackPreferences| {
                if params.remember_picture(picture) {
                    params.publish(picture, announcement(&publisher).as_ref());
                }
            }) as crate::runtime::Document
        };
        runtime.host = Some(mirror);
        Self {
            params,
            rack: Main::new(runtime),
            window: Arc::default(),
            line,
            pumping: Arc::new(AtomicBool::new(false)),
            publisher,
            playing: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// The span of one of the caller's audio calls, marked so the pump can see it.
///
/// Cleared on the way out however the call ends, including by a chain that panicked:
/// the door's own `drive` swallows panics before they reach here, but a rack that left
/// the mark up after one would be a rack whose pump is refused for the rest of the
/// session. See [`RackPlugin::playing`].
struct Inside(Arc<AtomicBool>);

impl Inside {
    /// Raise the mark and keep it raised until this is dropped.
    fn new(playing: &Arc<AtomicBool>) -> Self {
        playing.store(true, Ordering::Release);
        Self(playing.clone())
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Copy the announcement door out of its latch, if a panel has put one there.
///
/// The `GuiContext` is a cheap handle — one `Arc` — so copying it out under the
/// lock keeps every caller's borrow of the latch shorter than the CLAP call it is
/// about to make: a parameter push reaches into the host, and the host is allowed
/// to answer in any way a host answers, which is not a conversation to hold the
/// rack's own latch through.
fn announcement(publisher: &std::sync::Mutex<Option<GuiContext>>) -> Option<GuiContext> {
    publisher
        .lock()
        .map(|slot| slot.clone())
        .unwrap_or_default()
}

/// Bring the rack to rest at whatever it was asked to do last: a hosted rack's
/// open answers itself, on this thread, so a bounded handful of beats is the whole
/// of the wait — there is no driver to be slow, and no thread to join.
///
/// The bound is not a judgement about how long an open may take; it is the
/// refusal to spin inside a host's lifecycle call. A rack still busy when the
/// bound runs out says so in its own message line, and the next pump picks up
/// where this one left off.
fn settle(rack: &mut Runtime) {
    for _ in 0..32 {
        if !rack.busy() {
            break;
        }
        rack.tick();
    }
}

/// Open the CLAP a card's record names.
///
/// # Safety
/// Same boundary as the standalone's `main`, which is where this line of trust has
/// always been drawn: handing a path to [`Entry::load`] selects native code for this
/// process to execute, and no path or descriptor proves anything about it — the
/// operator has to trust the plugin and its CLAP contract. Standalone, that trust
/// is the act of dropping a file on the rack. Hosted, it is the act of loading a
/// rack whose session the host kept: the cards in that document are ones somebody
/// placed, in a rack somebody saved, and a rack that could not reopen them would be
/// a rack that loses the operator's work the first time it is saved.
#[allow(unsafe_code)] // SAFETY: stated on `open_entry`, which is the rack's one
// executable trust boundary as a plugin.
fn open_entry(path: &Path) -> Result<Entry, String> {
    unsafe { Entry::load(path) }
}

/// The rack's panel, in the shape a host is handed one: the rack's own canvas, in a
/// window the caller owns.
pub type RackEditor = nice_plugin::Editor<crate::gui::RackUi>;

/// What a host may do with a rack's panel: resize it either way, keep no ratio.
///
/// The rack's face is a canvas rather than a fixed design — the standalone is resized
/// freely every day, the cards are laid out for the width they are handed and the
/// roster scrolls when it is wider than the window — so there is no aspect for a host
/// to preserve, and no size below which this rack claims it stops working. That last
/// part is written as an absence on purpose. Eight panels here carry a `MIN_SIZE`
/// worked out from a design they scale to fit; the rack has never had one, and where
/// its toolbar stops fitting its own icons is a question nobody has asked its layout
/// yet. An invented floor would be a rule wearing a constant's clothes.
const PANEL_HINT: nice_plug::editor::ResizeHint = nice_plug::editor::ResizeHint {
    can_resize: true,
    can_resize_horizontally: true,
    can_resize_vertically: true,
    preserve_aspect_ratio: false,
    aspect_ratio_width: 0,
    aspect_ratio_height: 0,
    size_constraints: nice_plug::editor::SizeConstraints::Logical {
        min_size: None,
        max_size: None,
    },
};

/// What the rack says about a window it does not own, and what the caller says back.
struct RackWindow {
    /// The rectangle the panel is showing, as the caller last described it.
    logical: crossbeam::atomic::AtomicCell<nice_plug::editor::dpi::LogicalSize<f32>>,
    /// The scale of whatever screen that rectangle is on, which for a hosted panel is
    /// not a screen this process chose.
    scale: crossbeam::atomic::AtomicCell<f64>,
    /// Whether a panel is standing: the difference between a rack somebody is looking
    /// at and a rack that is only making sound.
    open: AtomicBool,
    /// The window the panel draws inside, as baseview named it when the panel
    /// spawned. Weak by construction: once the host takes the window back the
    /// handle answers nothing, and a canvas that asks again each time it needs
    /// it inherits that honesty — which is the whole reason the handle is kept
    /// rather than a cached integer.
    adopted: std::sync::Mutex<Option<nice_plugin::PlatformHandle>>,
}

impl Default for RackWindow {
    /// The size both doors open on, at the scale nobody has stated yet.
    ///
    /// [`crate::gui::START_SIZE`] is the standalone's own starting size, and it is
    /// offered here because it is a canvas size and not a window frame: what a rack
    /// needs to draw its cards in does not change because a host is holding it. This
    /// rack's saved window geometry — the rectangle `gui::run` honours for its own
    /// window, position and all — is deliberately *not* offered. That record belongs
    /// to a window this process owns; a rack in a host is being handed somewhere to
    /// draw, not given back somebody's old desktop position.
    fn default() -> Self {
        Self {
            logical: crossbeam::atomic::AtomicCell::new(nice_plug::editor::dpi::LogicalSize::new(
                crate::gui::START_SIZE[0] as f32,
                crate::gui::START_SIZE[1] as f32,
            )),
            // One, until the first `resized` says better: the scale of a window that
            // does not exist yet is not a fact this process can look up, and every
            // panel here starts the same way for the same reason.
            scale: crossbeam::atomic::AtomicCell::new(1.0),
            open: AtomicBool::new(false),
            adopted: std::sync::Mutex::new(None),
        }
    }
}

impl nice_plugin::WindowState for RackWindow {
    fn logical_size(&self) -> nice_plug::editor::dpi::LogicalSize<f32> {
        self.logical.load()
    }
    fn scale_factor(&self) -> f64 {
        self.scale.load()
    }
    fn resized(&self, size: nice_plugin::WindowSize) {
        self.logical.store(size.logical.cast());
        self.scale.store(size.scale_factor);
    }
    fn set_open(&self, value: bool) {
        self.open.store(value, Ordering::Release);
    }
    fn adopted(&self, window: nice_plugin::PlatformHandle) {
        if let Ok(mut slot) = self.adopted.lock() {
            *slot = Some(window);
        }
    }
}

impl RackWindow {
    /// The window the panel lives in, for the canvas that names the host's
    /// window to own its card frames with. `None` before the window exists
    /// and after the host has taken it back — the handle's own answer, not a
    /// policy added here.
    fn guest_parent(&self) -> Option<nice_plugin::PlatformHandle> {
        self.adopted.lock().ok().and_then(|slot| slot.clone())
    }
}

/// The panel a host opens, standing on the rack this instance made.
///
/// The closure is the shape every nice-\* panel hands nice-plugin, which is the point:
/// a host that opens a panel gets one built the same way wherever it came from. What a
/// rack's closure has to carry is the handle rather than a parameter mirror and a cell
/// per control, because a rack's state is its rack — its cards, its wires, its two
/// ends — and the canvas reads that through [`Main::frame`], the same door its own
/// frames use.
fn panel(
    rack: Main,
    window: Arc<RackWindow>,
    publisher: Arc<std::sync::Mutex<Option<GuiContext>>>,
) -> RackEditor {
    // The canvas is handed a door to this window, not the window: a hosted
    // rack's card frames answer to the host's own top-level window, and to
    // name it the canvas must ask, each time, whether the panel still has a
    // window to ask through — and [`RackWindow::guest_parent`] answers that
    // from a weak handle, which is the only honest answer about a window
    // somebody else owns.
    let seats = Arc::clone(&window);
    nice_plugin::Editor::new(
        window,
        nice_plugin::WindowConfig {
            title: "Nice Rack",
            // The absence from [`PANEL_HINT`], said in the one place a number is
            // required: not a size this rack would choose, a floor it does not claim.
            min_size: nice_plug::editor::dpi::LogicalSize::new(0.0, 0.0),
            resize_hint: PANEL_HINT,
        },
        move |context, _chords| {
            // The host's `GuiContext` is kept now, and that too is a decision: the
            // rack has exactly three numbers to flush — the two widths and the
            // revision, [`crate::PUBLISHED_IN_WIDTH`] and its two sentences beside
            // it — and a panel opening is the moment the host becomes reachable to
            // hear them. What the rack still refuses to take is the context as a
            // control surface: no row on this canvas pushes a value to the host that
            // wants one, every control here says what it is wired to, and the
            // picture itself still leaves by [`Runtime::host`], at the moment it
            // changes, with the context only carrying the announcement.
            if let Some(context) = context
                && let Ok(mut slot) = publisher.lock()
            {
                *slot = Some(context);
            }
            // The window's undo box is declined for the same kind of reason: this
            // rack's history is of whole documents, and a box the host's Ctrl-Z rings
            // would have the host's undo reaching for card moves it never made. The
            // canvas's own undo and redo buttons work in both doors.
            //
            // The next free card id is read from the rack, because a roster that came
            // back in a host's state blob has spent numbers this closure never saw,
            // and a canvas that handed out a worn one would seat two cards under one
            // id. A rack that refuses this thread gets `1` — and such a canvas
            // declines every beat it is offered, so it draws a backdrop and cannot
            // reach the cards to add to them. The alternative to declining is a panic
            // on a thread this rack did not make, which is the one thing a rack inside
            // a host may never be.
            let next_id = rack
                .hold(|rack| {
                    rack.cards
                        .iter()
                        .map(|card| card.id.0 + 2)
                        .max()
                        .unwrap_or(1)
                })
                .unwrap_or(1);
            let seats = Arc::clone(&seats);
            (
                crate::gui::backdrop(),
                crate::gui::canvas(
                    rack.clone(),
                    next_id,
                    Box::new(open_entry),
                    true,
                    Arc::new(move || seats.guest_parent()),
                ),
            )
        },
    )
}

impl Plugin for RackPlugin {
    const NAME: &'static str = "Nice Rack";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Every width pair the rack can be wired at, in an order that answers two
    /// questions at once.
    ///
    /// The list used to be one stereo entry, on the reasoning that a rack's width
    /// is a wish and the caller's frames the fact, so there was nothing to offer a
    /// host to pick. That reasoning held only while nobody downstream needed to
    /// *know*: a rack nested in another rack answers these numbers to the bus
    /// question its holder asks before wiring it, and a holder that can select one
    /// of these configs can wire a nested rack at the width its operator chose
    /// instead of at stereo whatever the cog said. So all four pairs are here. The
    /// order is not decoration: a holder may ask with one width instead of a pair,
    /// and whoever answers picks the first entry that fits that hand — so the two
    /// matched pairs sit where each ask lands, mono finding mono/mono first and
    /// stereo finding stereo/stereo, and a document written when stereo/stereo was
    /// the only answer still seats at exactly that. A host that selects nothing
    /// lands on the first entry, which is mono/mono: as a plugin the rack opens at
    /// the width a rack can always be wired at, and the operator widens either
    /// hand from the cog.
    ///
    /// What the list changes is the bus the caller wires, never the chain inside:
    /// the widths of [`crate::RackPreferences`] stay the wish they were, the chain
    /// is still built for them, and a caller wired at one width whose frames arrive
    /// at another is answered by the same jack selection [`crate::Width`] has always
    /// described — take the left, make both hands, leave the rest. The list is the
    /// door a considerate caller walks through, not a promise it is graded on.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    type Editor = RackEditor;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    /// The rack's panel, on request. A host asking for one is not a host asking for
    /// sound: this returns a window and changes nothing about the rack it shows, so a
    /// DAW that opens every instance's UI on load gets eleven canvases, one per rack,
    /// and eleven racks still doing exactly what they were doing.
    ///
    /// The window is not *ours* — nice-plugin builds it, parents it to whatever handle
    /// the host passed, and negotiates its size through [`RackWindow`] — which is why
    /// the rack's caption stays shut while it is open and the rack's status sentence is
    /// drawn on the canvas instead. See [`crate::gui::RackUi::hosted`].
    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Self::Editor> {
        Some(panel(
            self.rack.clone(),
            Arc::clone(&self.window),
            Arc::clone(&self.publisher),
        ))
    }

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        // Everything this closure needs has to be captured: the host's answer hands
        // back the task and nothing else, not the plugin it was made from. The mark
        // goes down before the work, so a rack that has more to do afterwards can ask
        // again — and a pump that died with the mark up would leave the rack standing
        // at a door nobody drives, with no way to ask for anything.
        let rack = self.rack.clone();
        let params = self.params.clone();
        let pumping = self.pumping.clone();
        let playing = self.playing.clone();
        let publisher = self.publisher.clone();
        Box::new(move |()| {
            pumping.store(false, Ordering::Release);
            // See `RackPlugin::playing`: this closure may be running inside the
            // caller's own `process` call, on a host that plays from the thread it
            // made the plugin on. The mark is already down, so the block that asked
            // will ask again, and this one goes on carrying sound instead.
            if playing.load(Ordering::Acquire) {
                return;
            }
            let _ = rack.hold(|runtime| {
                runtime.tick();
                params.remember(runtime, announcement(&publisher).as_ref());
            });
        })
    }

    fn activate(
        &mut self,
        _layout: &AudioIOLayout,
        config: &BufferConfig,
        context: &mut impl ActivateContext<Self>,
    ) -> bool {
        // A host restores state before it activates, so this is the first moment the
        // document this instance was saved with can be read — and the last moment
        // before there is a chain that would have to come down to change it.
        let rate = config.sample_rate;
        let held = self.rack.hold(|rack| {
            // The rack's own first open, queued when it was made at a rate nobody
            // had named. Coming to rest here is not tidiness: `apply` refuses an ask
            // while the rack is between chains, and this is the one ask that must not
            // be refused.
            settle(rack);
            let picture = if self.params.document().is_empty() {
                None
            } else {
                match ron::from_str::<crate::RackPreferences>(&self.params.document()) {
                    Ok(picture) => Some(picture),
                    // A state that is not this rack's picture — a parameter panel's
                    // list of numbers, a file hand-edited past parsing, another
                    // plugin's blob that a host moved here — is refused as a load
                    // refuses it: the rack starts as itself and says why, rather than
                    // half-wearing a picture.
                    Err(error) => {
                        rack.message = format!("That state was not this rack's picture ({error})");
                        return None;
                    }
                }
            };
            // Widths and rate first, so the chain the picture asks for is built at
            // the rate it will run at rather than twice — once at a guessed rate and
            // again at the real one.
            let settings = Settings {
                preferences: picture.as_ref().cloned().unwrap_or_default(),
                sample_rate: Some(rate),
                output_sample_rate: Some(rate),
                ..Default::default()
            };
            if let Err(error) = rack.apply(settings) {
                rack.message = error;
                return None;
            }
            settle(rack);
            if let Some(picture) = picture {
                let mut load = |path: &Path| -> Result<Entry, String> { open_entry(path) };
                let roster = match runtime::roster(&picture, &mut load) {
                    Ok(roster) => roster,
                    // Refused outright, exactly as a named load is: a rack that came
                    // up with four of its six cards is a rack the operator cannot
                    // trust, and the words say which card refused to come back.
                    Err(error) => {
                        rack.message = error;
                        return None;
                    }
                };
                if !rack.wear_picture(picture.current_preset.clone(), roster, &picture) {
                    return None;
                }
                settle(rack);
            }
            self.params
                .remember(rack, announcement(&self.publisher).as_ref());
            Some(rack.chain_latency())
        });
        // `hold` answers twice: whether the rack could be reached at all, and what
        // it said once it was. Both refusals mean the same thing to a host — this
        // plugin did not come up — and the rack's own sentence, written above, is
        // where the reason is.
        match held.flatten() {
            Some(latency) => {
                context.set_latency_samples(u32::try_from(latency).unwrap_or(u32::MAX));
                true
            }
            // Nothing is wired up, and a host that is told so can say so. The rack's
            // own sentence is already written by the time we get here: the host's
            // browser shows the plugin's name, not its message line, so the reason
            // goes where the operator reads it — into the standalone's title bar, into
            // a hosted rack's canvas, and here back to the host.
            None => false,
        }
    }

    fn deactivate(&mut self) {
        // The caller has stopped asking for sound, so the chain comes down and stays
        // down: the rack keeps what its plugins are — their parameters and byte-states,
        // which the document carries — and gives back the live instances, the running
        // chain and the door. `Runtime::stop_line` is the same coming-down a roster
        // edit has always done, chosen because a hosted rack's caller has by
        // definition stopped calling: nothing is driving the slot, so the rack drives
        // the block that answers the stop itself, over nothing.
        //
        // A rack that is merely between chains keeps none of this: a host that
        // deactivates and activates again — the way a host does when the operator
        // changes the block size — gets its chain back up at `activate`, which is where
        // every hosted rack's chain is built.
        let _ = self.rack.hold(|rack| {
            rack.stop_line();
            settle(rack);
            self.params
                .remember(rack, announcement(&self.publisher).as_ref());
        });
    }

    fn reset(&mut self) {
        // Nothing to rest: a rack's chain does not depend on the transport, and the
        // plugins inside it have their own reset, which the rack's own start has
        // never asked for. A host may also call this on its audio thread, where the
        // rack is not reachable at all.
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // Every path below drives the chain, and a chain that is not there — between
        // chains, after a stop, after a death — writes silence over the whole span.
        // That is the door's promise, not this loop's, which is why there is no
        // `if` for it here and no unwritten output a host could ever play.
        let _inside = Inside::new(&self.playing);
        let mut input = [[0.0f32; crate::runtime::BLOCK]; 2];
        let mut output = [[0.0f32; crate::runtime::BLOCK]; 2];
        for (_, block) in buffer.iter_blocks(crate::runtime::BLOCK) {
            let frames = block.samples();
            for (channel, hand) in input.iter_mut().enumerate() {
                // A caller with one hand only is answered the way the rack answers a
                // one-channel wire: the same signal in both hands, rather than a
                // silent right that every card downstream would have to know about.
                let source = block
                    .get(channel)
                    .or_else(|| channel.checked_sub(1).and_then(|_| block.get(0)));
                match source {
                    Some(source) => hand[..frames].copy_from_slice(&source[..frames]),
                    // A caller that hands no audio at all — a note-only buffer — is
                    // answered silence, not the block before this one.
                    None => hand[..frames].fill(0.0),
                }
            }
            // Two hands of one array, borrowed at once: the door takes both outputs
            // in one call, and two mutable borrows of the same array in one
            // expression are exactly what the borrow checker should refuse.
            let (left, right) = output.split_at_mut(1);
            self.line.drive(
                &input[0][..frames],
                &input[1][..frames],
                &mut left[0][..frames],
                &mut right[0][..frames],
            );
            for (channel, hand) in block.into_iter().enumerate().take(2) {
                hand[..frames].copy_from_slice(&output[channel][..frames]);
            }
        }
        self.ask(context);
        ProcessStatus::Normal
    }
}

impl RackPlugin {
    /// Ask the host to come back to its main thread, once, if the rack has business
    /// it has not already asked for a chance at.
    ///
    /// This is the only way a hosted rack gets a main-thread beat with no window
    /// open: the wrapper's `on_main_thread` is a one-shot answer to one request, not
    /// a timer, and nothing fires at all unless somebody asks. `process` is the one
    /// call that runs regularly and can still ask, and the mark is what keeps a host
    /// playing at a hundred blocks a second from being asked a hundred times a
    /// second — one request per pump, and the pump clears the mark before it works so
    /// the next ask is allowed as soon as this one has been served.
    fn ask(&mut self, context: &mut impl ProcessContext<Self>) {
        if !self.pumping.swap(true, Ordering::AcqRel) {
            context.execute_gui(());
        }
    }
}

impl ClapPlugin for RackPlugin {
    const CLAP_ID: &'static str = crate::CLASS_ID;
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "A rack of CLAP plugins — a chain of cards, trims and meters — as a plugin \
         itself; independent and unaffiliated",
    );
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/README.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    /// A rack is neither an effect nor an instrument: it is whatever is in it, wired
    /// together. `instrument` and `audio-effect` are both true of a rack with cards
    /// in it and both unremarkable about one, so the pair is said plainly and the
    /// mixer's own word says what the box does with several things at once.
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Instrument,
        ClapFeature::Analyzer,
    ];
}

impl Vst3Plugin for RackPlugin {
    /// Sixteen bytes, exactly, and different from every other member's: two plugins
    /// claiming one class id is a host that loads the wrong one.
    const VST3_CLASS_ID: [u8; 16] = *b"FrostNiceRack001";
    /// The rack's own word for itself, in the tongue a VST3 host files plugins by.
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Fx,
        Vst3SubCategory::Instrument,
        Vst3SubCategory::Tools,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a host keeps for a rack it added and never opened: an empty rack, which is
    /// a wire — and *not* the rack that happens to be saved on this machine.
    ///
    /// `Default` builds its runtime from `Settings::default()` rather than from
    /// `Settings::load()`, and that distinction is the recursion door. The standalone's
    /// record lives in the working directory, which is also where a plugin's working
    /// directory is, so a body that went looking for it would wear whatever the
    /// operator's rack held last — including, since a card may be a rack, a card that
    /// is this same plugin. One level per read, in a process whose caller never mentioned
    /// a file. The picture a hosted instance starts with has to come from its caller or
    /// not at all, which is why `Runtime::hosted` has no path either
    /// (`runtime::tests::a_rack_with_no_window_opens_no_file_and_writes_no_file`).
    #[test]
    fn an_instance_nobody_opened_is_an_empty_rack_and_not_this_machines_saved_one() {
        let plugin = RackPlugin::default();
        let text = plugin.params.document();
        assert!(
            text.contains("(plugins:[]"),
            "an instance nobody opened should be a rack with nothing in it: {text}"
        );
        // The empty card list is an answer, not a stub string: the same picture carries
        // the rack's numbers and the widths its two ends wish for, so `plugins:[]` is
        // the rack saying it holds nothing rather than saying nothing.
        assert!(text.contains("meter_gate_db"), "{text}");
        assert!(text.contains("input_width"), "{text}");
        assert_eq!(
            plugin
                .rack
                .hold(|rack| (rack.persistence_path.is_none(), rack.cards.len()))
                .expect("this thread made the rack, so this thread may look at it"),
            (true, 0),
            "a rack a host made owns no record and holds no cards"
        );
    }

    /// The rack's three published numbers, checked at the source they are read
    /// from: the parameter objects themselves, which is what a host's ordinary
    /// `get_value` answers from and what the outer rack polls on its beat.
    ///
    /// The three exist for one reason — an outer rack has no other door into a
    /// nested one's document — so the ledger is the whole test: hidden and
    /// non-automatable (a DAW's generic view should not offer them, and a lane over
    /// a rack would automate nothing), the widths carrying the picture's own ends
    /// rather than what the last panel happened to show, and the revision moving on
    /// every real edit and at nothing else, since a holder that re-saved an instance
    /// on a stale signal would be a holder undoing nothing, and one that missed a
    /// real edit would be keeping yesterday's rack.
    #[test]
    fn a_hosted_rack_publishes_its_widths_and_moves_its_revision_only_on_news() {
        use nice_plug::prelude::{Param as _, ParamFlags as Flags};
        let plugin = RackPlugin::default();
        for param in [
            &plugin.params.published_in,
            &plugin.params.published_out,
            &plugin.params.published_revision,
        ] {
            assert!(param.flags().contains(Flags::HIDDEN), "{}", param.name());
            assert!(
                param.flags().contains(Flags::NON_AUTOMATABLE),
                "{}",
                param.name()
            );
        }
        assert_eq!(plugin.params.published_in.name(), crate::PUBLISHED_IN_WIDTH);
        assert_eq!(
            plugin.params.published_out.name(),
            crate::PUBLISHED_OUT_WIDTH
        );
        assert_eq!(
            plugin.params.published_revision.name(),
            crate::PUBLISHED_REVISION
        );
        // A rack nobody has touched publishes the pair it opens at — one channel
        // each way, said as the row says it, zero — and one turn of the revision:
        // `Default` wrote the first picture down, and writing news is what moves
        // the number.
        assert_eq!(plugin.params.published_in.value(), 0);
        assert_eq!(plugin.params.published_out.value(), 0);
        let first = plugin.params.published_revision.value();
        // A pump with nothing to report moves nothing: remembering the same picture
        // is not news, and a revision that moved on every beat would train a holder
        // to re-save the same bytes forty times a second.
        plugin
            .rack
            .hold(|rack| plugin.params.remember(rack, None))
            .expect("this thread made the rack");
        assert_eq!(
            plugin.params.published_revision.value(),
            first,
            "remembering the picture the rack already had is not news"
        );
        // The ends the operator names on the settings page are the widths published,
        // without a panel in sight: the value is written where a query reads it, and
        // the event push is only the knock that comes with it when a host is listening.
        let changed = plugin
            .rack
            .hold(|rack| {
                // The first chain has to exist before an ask can rewire it: a body
                // at rest has never had one, and `apply` refuses between chains —
                // which is the same order `activate` keeps, settle first.
                settle(rack);
                let asked = rack
                    .set_ends(Some(crate::Width::Stereo), Some(crate::Width::Mono))
                    .is_ok();
                settle(rack);
                asked && {
                    plugin.params.remember(rack, None);
                    true
                }
            })
            .expect("this thread made the rack");
        assert!(
            changed,
            "the rack should agree to be rewired with nothing running"
        );
        assert_eq!(
            plugin.params.published_in.value(),
            1,
            "the published IN follows the picture, not the panel: one step, mono→stereo"
        );
        assert_eq!(
            plugin.params.published_out.value(),
            0,
            "and the OUT stayed at its opening value, said as zero"
        );
        assert_eq!(
            plugin.params.published_revision.value(),
            first + 1,
            "and one real edit is exactly one turn"
        );
    }

    /// One rack, two doors, and neither can take a second borrow.
    ///
    /// The canvas opens [`Main::frame`] for a beat; the host's calls open
    /// [`Main::hold`]. Both are checked, in both directions, and what they do when the
    /// door is busy is *decline* — the alternative is a panic, and a panic from a frame
    /// or a lifecycle call lands on a thread this rack did not make. The third case is
    /// the latch that has been here all along: a handle that reaches another thread
    /// finds no rack at all, which is what keeps the plugin instances inside a chain
    /// on the thread that made them.
    #[test]
    fn a_busy_rack_declines_and_neither_door_takes_two_borrows() {
        let rack = Main::new(Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        }));
        // A frame holds it: the host's call declines...
        let beat = rack.frame().expect("nobody is standing in the way");
        assert!(
            rack.hold(|_| ()).is_none(),
            "a lifecycle call that arrives during a frame says so rather than \
             taking a second borrow"
        );
        // ...and so does a second frame, which is the same promise from the other side.
        assert!(
            rack.frame().is_none(),
            "a frame does not stack on the frame already drawing"
        );
        drop(beat);
        // Released, both doors work again — so the declines above were the borrow,
        // not a latch that had quietly latched shut.
        assert_eq!(rack.hold(|_| 7), Some(7));
        drop(rack.frame().expect("the beat after a released one"));
        // And a handle on a thread the rack never met gets nothing at all.
        let other = rack.clone();
        let declined = std::thread::spawn(move || other.frame().is_none())
            .join()
            .expect("the thread answered");
        assert!(declined, "a frame on a stranger's thread paints no rack");
        let other = rack.clone();
        let declined = std::thread::spawn(move || other.hold(|_| ()).is_none())
            .join()
            .expect("the thread answered");
        assert!(declined, "nor does a lifecycle call on one");
    }

    /// The four pairs a caller may wire a rack at, and where a one-handed ask lands.
    ///
    /// A nested rack's width reaches its holder through these entries — the holder
    /// selects one and every port question the instance then answers is about that
    /// bus — so the list is part of the rack's contract with whoever holds it, and
    /// this test is its ledger: four entries, no pair missing, and each matched
    /// pair sitting where a holder that asks with one width rather than a pair
    /// finds it — mono first at index zero, stereo's match at index two — because
    /// a document written when stereo/stereo was the only answer re-seats at
    /// exactly that. The first entry is also what a document of silences asks for,
    /// so the cog and the bus agree before anybody touched either.
    #[test]
    fn the_rack_offers_every_pair_it_can_be_wired_at() {
        let width = |l: &AudioIOLayout| {
            (
                l.main_input_channels.map(|c| c.get()),
                l.main_output_channels.map(|c| c.get()),
            )
        };
        let layouts = RackPlugin::AUDIO_IO_LAYOUTS;
        assert_eq!(layouts.len(), 4, "two hands, each mono or stereo");
        assert_eq!(width(&layouts[0]), (Some(1), Some(1)), "first is mono/mono");
        assert_eq!(width(&layouts[1]), (Some(1), Some(2)));
        assert_eq!(
            width(&layouts[2]),
            (Some(2), Some(2)),
            "a holder asking with one stereo hand gets the pair old racks were saved at"
        );
        assert_eq!(width(&layouts[3]), (Some(2), Some(1)));
        let silence = crate::RackPreferences::default();
        assert_eq!(
            (
                silence.ends().0.channels().count(),
                silence.ends().1.channels().count()
            ),
            (1, 1),
            "the first layout is what a document of silences asks for"
        );
    }
}

nice_export_clap!(RackPlugin);
nice_export_vst3!(RackPlugin);
