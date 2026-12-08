//! Presets for the whole family: one file, two icons, one A/B.
//!
//! This module is the single place preset behaviour lives, so a player who
//! learns it on one panel knows it on every panel. [`Saver`] owns the two
//! icons' flows — the list, the naming, the file — and [`Compare`] owns the
//! space-bar comparison; the panel supplies the picture, applies pictures back,
//! and draws the name row with [`draw_name`].
//!
//! # Saving, as every plugin must behave
//!
//! 1. **Enabled by work, not by mood.** The save icon is inked live only while
//!    the panel's undo stack has a step to take back — the panel passes
//!    `can_undo()` as `dirty`. An untouched panel shows the pending icon and
//!    answers no press.
//! 2. **Click opens the list.** The dropdown lists the saved slots from the
//!    plugin's `<name>_presets.ron`, always followed by the one slot the file
//!    never holds: [`NEW`] ("new"). The load list ends with that same row under
//!    [`DEFAULT`] ("Default"), since going back is not the same ask as naming.
//!    With an empty file — or a first-ever
//!    panel — `new` is the selected row. A slot the panel remembers as current
//!    is selected instead, so the second save of a session starts on its name.
//! 3. **A row becomes a name.** Pressing Enter on the selected row, or clicking
//!    any row, turns it into a line edit that stands exactly where the row
//!    stood, the row's own size and place: the box never grows as the name
//!    grows, and text too long for the row scrolls beneath the caret instead.
//!    `new` starts with an empty buffer, a named row with its name and the
//!    text selected — so Enter without typing keeps the name. Escape aborts the whole save: nothing is written, the
//!    stack keeps its steps, the icon stays live.
//! 4. **Enter saves.** The typed name, trimmed, is the slot: an existing name
//!    is replaced where it stands, a new one is appended. The file is written
//!    atomically; a refused write leaves the edit open and the reason shown.
//!    On success the panel receives [`Outcome::Saved`] and — this is the
//!    contract, not a suggestion — clears its undo stack and settles the
//!    comparison ([`Compare::settled`]), because the picture is now kept and
//!    the road taken to it is behind the player. The save icon goes dark with
//!    the emptied stack.
//!
//! # Loading
//!
//! The load icon answers every press — there is always something a panel can
//! be restored to. Its list is the same one, and its last row, labelled
//! [`DEFAULT`] ("Default"), means the panel's own default picture: choosing it
//! is a deliberate reset. A row is
//! applied on click or Enter with no naming step, and Escape closes the list
//! touching nothing. And a saved row can die: Delete — or Backspace, the code
//! a Mac keyboard's delete key answers to, or the Ctrl-X cut chord — asks the
//! whole window: [`crate::modal::confirm`] centres `Delete preset "name"?`
//! over a dimmed panel with yes and no, and Escape is no. Yes rewrites the
//! file without the slot and the list goes on without it. The last row cannot
//! be deleted, and a slot's disappearance never renames the panel: the
//! file forgets, the session does not. [`Saver`] reports [`Outcome::Loaded`]:
//! a slot carries its name and payload, the `Default` row carries neither, and the panel
//! restores its own defaults when it sees neither — which is why the defaults
//! belong to the panel and not to this module. Loading is a save in reverse: the panel clears its
//! undo stack — the picture is kept again, in the other direction — and hands
//! [`Compare::replaced`] the picture the load just replaced, which is the one
//! the space bar then recalls. The panel remembers the reset
//! as its current slot under the module's word [`DEFAULT`] ("Default"), so the
//! name row says what the panel is showing even after a reset; that word is
//! never a stored slot name.
//!
//! # The current slot, and the name row
//!
//! The slot a panel last saved to or loaded from belongs to the plugin's
//! *state*, not to this module: the panel stores the outcome's name in a
//! persistent parameter (`#[persist]`) so the host — a DAW, or the rack —
//! writes it into the saved session and reads it back, and the standalone
//! remembers it in its settings file beside the control positions it already
//! keeps. The panel feeds that name back through [`Saver::remember`] every
//! frame, so a restored session opens knowing its own name, and shows it in
//! the header with [`draw_name`], which also draws the comparison's two names
//! and dims whichever the player is not looking at. What does not fit the
//! space between the header's fields and the load icon is shortened with
//! `...`.
//!
//! # A/B comparison
//!
//! The comparison remembers one picture: the one the panel **gave up**. A
//! transition creates the memory — a load arrives and [`Compare::replaced`]
//! is handed the picture the controls held as it happened, or the first edit
//! after a settle leaves the untouched picture behind and the panel writes
//! that picture down before applying the edit. So on A, loading B remembers
//! A; editing the settled A remembers A, and the edited version is what the
//! panel is showing.
//!
//! Space steps onto the remembered picture and off it again
//! ([`Compare::toggle`]): the side stepped off keeps whatever the controls
//! held when the player left it, so edits survive the step and belong to the
//! side they were made on. While the memory is shown the name row shows both
//! names, the hidden side dimmed. Escape steps back to the current picture
//! and leaves the memory where it stands ([`Compare::escape`]) — a way back,
//! not a way out — and the excursion records no undo steps at all, jump or
//! edit, so it leaves the current picture and the undo stack exactly as the
//! step found them. Enter settles the shown
//! picture as the current one ([`Compare::commit`]), under the name it was
//! shown by, with a load's contract — the panel clears its undo stack and
//! writes the name into its state. A save settles the panel too
//! ([`Compare::settled`]): the picture just saved is kept, nothing was given
//! up, and the next first edit starts the next memory. Stepping onto or off
//! a whole picture is a whole-panel jump, like loading: the panel writes it
//! without recording undo steps.
//!
//! # The file
//!
//! `<name>_presets.ron`, in the process working directory — the same policy
//! [`Settings`](crate::Settings) states for its own file: a flat list of slots,
//! each a name and the plugin's picture — [`Values`] for a parameter panel, a
//! single [`Text`](Payload::Text) document for a panel whose picture is a
//! whole graph — in the order the player saved them. A missing file is an
//! empty collection, not an error; a broken
//! one is reported and the list starts empty rather than pretending. Values
//! are f64 under the parameter ids the host sees, which keeps a preset honest
//! across a rebuild that reorders fields but not ids.
//!
//! # The plugin's side
//!
//! The module never touches parameters: the panel hands a `capture` closure
//! that returns the current picture as [`Values`], saves by the ids
//! `param_map()` publishes, and applies an outcome by writing the same
//! vocabulary back through its own control door — `controls::set`, the way an
//! operator edit travels — so host automation and the standalone cells keep
//! the rules they have today.
//!
//! ```ignore
//! match saver.chrome(ctx, &font, &icons, [w, h], fit, &arrows, ui.history.can_undo(),
//!                    save_hot, load_hot, pressed, dt, || picture()) {
//!     Some(Outcome::Saved { name }) | Some(Outcome::Loaded { name, .. }) => {
//!         ui.history = History::default(); // the contract, discharged by the panel
//!     }
//!     None => {}
//! }
//! ```
//!
//! Until a plugin wires [`Saver::chrome`] it keeps drawing both icons through
//! [`draw_pending`], which is what the un-wired panels still do.

use crate::dropdown::{DropdownLayout, Placement, draw_dropdown, menu_size};
use crate::fonts::{ICON_PRESET_LOAD, ICON_PRESET_SAVE};
use crate::history::buttons::Pair;
use crate::knob::{GREEN, MUTED, PANEL, TEXT};
use frost::{Color, Context, InputKind, KeyCode, TextInput};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The slot the file never holds. On the save list choosing it names a preset
/// instead of replacing one; on the load list the same last row is labelled
/// [`DEFAULT`] instead, because there it is no invitation to name anything but a
/// request to go back to the defaults. It always stands last in the list.
pub const NEW: &str = "new";

/// The word a panel shows when its current slot is the factory picture — the
/// load list's last row, labelled with this same word so the offer and the
/// answer read alike. A name for the name row, never a stored slot name.
pub const DEFAULT: &str = "Default";

/// The word a panel shows for a picture that belongs to no slot: the work in
/// progress before its first save, which is what the comparison's A side
/// starts as.
pub const LIVE: &str = "live";

/// One saved picture: the parameter ids exactly as the host sees them, and
/// the plain values the panel showed when the player pressed Enter.
pub type Values = Vec<(String, f64)>;

/// The picture itself, in whichever tongue the panel speaks. The parameter
/// panels write [`Values`](Payload::Values): host-visible ids and numbers.
/// A panel whose picture is a whole document — the rack, whose preset is a
/// roster, a routing and per-plugin byte-state — writes
/// [`Text`](Payload::Text): one string the panel itself reads back. One
/// file and one flow serve both tongues; a panel that meets a payload it
/// cannot read answers as the [`DEFAULT`] row does, which is the one
/// picture that is always true.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Payload {
    Values(Values),
    Text(String),
}

impl From<Values> for Payload {
    fn from(values: Values) -> Self {
        Self::Values(values)
    }
}

impl From<String> for Payload {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

/// What a frame of [`Saver::chrome`] decided, in the panel's terms.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The file holds this picture under this name now. Clear the undo stack
    /// and settle the comparison; the save icon goes dark.
    Saved { name: String },
    /// Restore this picture. `None` name and an empty payload mean the panel's
    /// own default picture - the load list's `Default` row, whose defaults are
    /// the panel's business, not this module's — and a payload the panel
    /// cannot read answers the same way, because a reset is the only honest
    /// thing left to apply. The same contract as
    /// a save, read backwards: clear the stack and remember the name (or
    /// [`DEFAULT`] itself) as the current slot — and hand [`Compare::replaced`]
    /// the picture the load displaced, the one the space bar recalls.
    Loaded {
        name: Option<String>,
        payload: Payload,
    },
}

/// One saved slot: a name, and a picture in one of the two tongues. A
/// `Text` slot carries no values and a `Values` slot no text, and the
/// skip-when-empty fields keep a values-only file byte-for-byte what it
/// was before documents could live beside numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Slot {
    name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    values: Values,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl Slot {
    fn payload(&self) -> Payload {
        match &self.text {
            Some(text) => Payload::Text(text.clone()),
            None => Payload::Values(self.values.clone()),
        }
    }
}

/// The file: the saved slots, in the order the player saved them. Saving
/// under a name that exists replaces that slot where it stands — the list is
/// the player's, and the order is theirs too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    #[serde(default)]
    slots: Vec<Slot>,
}

impl Collection {
    /// Where a plugin's preset file lives: the process working directory, by
    /// the policy [`Settings::path`](crate::Settings::path) states for its kind.
    pub fn path(file_name: &str) -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(file_name)
    }

    /// Read a file. A missing one is an empty collection with no complaint; a
    /// broken one is reported with the words the parser chose and reads as
    /// empty, because overwriting an unreadable file the player might still
    /// want to rescue is the panel's decision to make, not this reader's.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Err(problem) if problem.kind() == std::io::ErrorKind::NotFound => {
                (Self::default(), None)
            }
            Err(problem) => (
                Self::default(),
                Some(format!("could not read {}: {problem}", path.display())),
            ),
            Ok(text) => match ron::from_str::<Self>(&text) {
                Ok(collection) => (collection, None),
                Err(problem) => (
                    Self::default(),
                    Some(format!("{}: {problem}", path.display())),
                ),
            },
        }
    }

    /// Write the file: bytes into a sibling, then one rename, so a reader
    /// never sees half a collection.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(|problem| problem.to_string())?;
        let temp = path.with_extension("ron.tmp");
        std::fs::write(&temp, text).map_err(|problem| format!("{}: {problem}", temp.display()))?;
        std::fs::rename(&temp, path).map_err(|problem| format!("{}: {problem}", path.display()))
    }

    /// Save under `name`: replace the slot that holds it — in whichever
    /// tongue the payload speaks, discarding the other's leftovers — or
    /// append.
    pub fn insert(&mut self, name: String, payload: impl Into<Payload>) {
        let (values, text) = match payload.into() {
            Payload::Values(values) => (values, None),
            Payload::Text(text) => (Vec::new(), Some(text)),
        };
        match self.slots.iter_mut().find(|slot| slot.name == name) {
            Some(slot) => {
                slot.values = values;
                slot.text = text;
            }
            None => self.slots.push(Slot { name, values, text }),
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The name of slot `index`, or `None` past the saved list — which is the
    /// `new` row's index, and every caller of this reads it that way.
    pub fn name(&self, index: usize) -> Option<&str> {
        self.slots.get(index).map(|slot| slot.name.as_str())
    }

    /// Drop the slot named `name`, if there is one; answers with whether a
    /// slot went. The order of the rest belongs to the player and stays
    /// exactly as it was.
    pub fn remove(&mut self, name: &str) -> bool {
        match self.index_of(name) {
            Some(index) => {
                self.slots.remove(index);
                true
            }
            None => false,
        }
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|slot| slot.name == name)
    }

    fn payload(&self, index: usize) -> Option<Payload> {
        self.slots.get(index).map(Slot::payload)
    }
}

/// Where a preset list or the name field stands this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Stage {
    #[default]
    Closed,
    /// The save list: a row opens the name field.
    Choosing,
    /// The load list: a row answers at once.
    ChoosingLoad,
    Naming,
}

/// The two icons, their lists and the name field. One per panel, owned by
/// the panel, holding the state that must survive between frames: the list's
/// scroll, the remembered current slot, the half-typed name.
pub struct Saver {
    file: PathBuf,
    collection: Collection,
    /// Why the list is empty despite the file not being missing, or why the
    /// last write was refused. Shown under the popup, cleared by a good save.
    error: Option<String>,
    stage: Stage,
    /// The highlighted row of the list: a saved slot, or `collection.len()`
    /// for `new`.
    picked: usize,
    /// The slot this panel calls current. The panel keeps the authoritative
    /// copy in its persistent parameter and feeds it back through
    /// [`Saver::remember`] every frame; this is where the lists highlight it.
    current: Option<String>,
    /// The naming field, wearing [`InputKind::Name`]: what is typed here
    /// becomes a row of `<name>_presets.ron`, so the characters that would
    /// turn a name into a path stay out and the ones a name is made of — a
    /// hyphen, a plus, the user's own alphabet — get in.
    input: TextInput,
    scroll: f32,
    dragging: bool,
    /// Enter is a commit everywhere in these flows, so every Enter is taken on
    /// its rising edge, and a field opened by Enter starts armed against the
    /// held key — otherwise the press that opened the name edit would also
    /// close it, saving before the player typed a character.
    was_enter: bool,
    armed_enter: bool,
    /// The press that opened a list must not also be read by the list —
    /// the icon stands outside the popup and would count as a closing click.
    opening: bool,
    /// The slot the Delete key picked out, awaiting the modal's answer.
    /// `Some` is the whole of the modal's state: the question is its name.
    confirming: Option<String>,
}

impl Saver {
    /// Bind to a file name in the working directory — `nice-echo-presets.ron`
    /// for the echo panel, and the like for every sibling.
    pub fn new(file_name: &str) -> Self {
        Self::at(Collection::path(file_name))
    }

    /// Bind to an explicit path: the tests, and anything that outgrows the
    /// working directory first.
    pub fn at(path: PathBuf) -> Self {
        Self {
            file: path,
            collection: Collection::default(),
            error: None,
            stage: Stage::Closed,
            picked: 0,
            current: None,
            input: TextInput::default().with_kind(InputKind::Name),
            scroll: 0.0,
            dragging: false,
            was_enter: false,
            armed_enter: false,
            opening: false,
            confirming: None,
        }
    }

    /// The save icon's answer box, exactly as [`Pair::press`] measures its
    /// arrows: a square of `touch` around the slot's centre. Pure, because a
    /// press is decided outside this widget and the panel's hit order reads
    /// this before anything under the icon could answer.
    pub fn save_hit(chrome: &Pair, at: [f32; 2]) -> bool {
        Self::icon_hit(chrome, positions(chrome)[1], at)
    }

    /// The load icon's box, measured the same way — the folder is only one
    /// step further left.
    pub fn load_hit(chrome: &Pair, at: [f32; 2]) -> bool {
        Self::icon_hit(chrome, positions(chrome)[0], at)
    }

    fn icon_hit(chrome: &Pair, icon: [f32; 2], at: [f32; 2]) -> bool {
        (at[0] - icon[0]).abs() <= chrome.touch && (at[1] - icon[1]).abs() <= chrome.touch
    }

    /// Open the save list. The file is re-read here rather than cached across
    /// the session: a second panel instance may have just saved, and a player
    /// reopening a dropdown expects to meet the file, not a memory of it.
    pub fn open(&mut self) {
        self.read_file();
        // The current slot is the row to name again; with no current, `new`
        // — and on an empty file `new` is all there is.
        self.picked = self
            .current
            .as_deref()
            .and_then(|name| self.collection.index_of(name))
            .unwrap_or(self.collection.len());
        self.stage = Stage::Choosing;
        self.opening = true;
        self.scroll = 0.0;
    }

    /// Open the load list. There the current slot is only where the eye
    /// starts: with a current slot that still exists, its row; with slots but
    /// no current, the first; with none, `new` — the factory picture, which
    /// is the only thing an empty list can offer.
    pub fn open_load(&mut self) {
        self.read_file();
        self.picked = self
            .current
            .as_deref()
            .and_then(|name| self.collection.index_of(name))
            .or_else(|| (0..self.collection.len()).next())
            .unwrap_or(self.collection.len());
        self.stage = Stage::ChoosingLoad;
        self.opening = true;
        self.scroll = 0.0;
    }

    fn read_file(&mut self) {
        let (collection, problem) = Collection::load(&self.file);
        self.collection = collection;
        self.error = problem;
    }

    /// A list or the name field is open: the panel suppresses its control
    /// pointer the way it does for its dropdowns, and routes no other
    /// control a press this frame.
    pub fn active(&self) -> bool {
        self.stage != Stage::Closed
    }

    /// The name field is open: keys belong to it alone, so the panel drops
    /// its undo chords the way it drops them for the tempo field.
    pub fn naming(&self) -> bool {
        self.stage == Stage::Naming
    }

    /// Adopt the panel's current slot: the persistent parameter's name, fed
    /// back every frame, or `None` while the panel belongs to no slot.
    pub fn remember(&mut self, name: Option<String>) {
        self.current = name;
    }

    /// The row the list will open on: a saved slot or `len()` for `new`.
    pub fn picked(&self) -> usize {
        self.picked
    }

    /// Draw both preset icons over the panel's chrome and run both flows,
    /// reporting what this frame decided. `dirty` is the panel's
    /// `can_undo()` — the save icon answers only while it is set, the load
    /// icon always; the `_hot` flags are its hover reaching each icon;
    /// `pressed` is the frame's left-press edge. `capture` is read exactly
    /// once, at the moment of saving; the lists read the pointer themselves
    /// from `ctx`, so the panel's suppressed copy is none of this widget's
    /// business.
    #[allow(clippy::too_many_arguments)]
    pub fn chrome(
        &mut self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        icons: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
        dirty: bool,
        save_hot: bool,
        load_hot: bool,
        pressed: bool,
        dt: f32,
        capture: impl FnOnce() -> Payload,
    ) -> Option<Outcome> {
        self.draw_icons(ctx, icons, chrome, dirty, save_hot, load_hot);
        let decided = match self.stage {
            Stage::Closed => None,
            Stage::Choosing => {
                self.choosing(ctx, font, window, fit, chrome, pressed);
                None
            }
            Stage::ChoosingLoad => self.choosing_load(ctx, font, window, fit, chrome, pressed),
            Stage::Naming => self
                .run_naming(ctx, font, window, fit, chrome, dt, capture)
                .map(|name| Outcome::Saved { name }),
        };
        self.was_enter = ctx.key_down(KeyCode::Enter);
        decided
    }

    fn draw_icons(
        &self,
        ctx: &mut Context,
        icons: &Arc<[u8]>,
        chrome: &Pair,
        dirty: bool,
        save_hot: bool,
        load_hot: bool,
    ) {
        let [load, save] = positions(chrome);
        // The folder is always worth a press — there is always a picture to
        // come back to. The disk answers only while there is work to keep.
        ctx.text(
            load[0],
            load[1],
            icons,
            ICON_PRESET_LOAD,
            chrome.size,
            chrome.ink.weight,
            if load_hot {
                chrome.ink.hot
            } else {
                chrome.ink.live
            },
            chrome.ink.z,
        );
        let ink = if !dirty {
            chrome.ink.empty
        } else if save_hot {
            chrome.ink.hot
        } else {
            chrome.ink.live
        };
        ctx.text(
            save[0],
            save[1],
            icons,
            ICON_PRESET_SAVE,
            chrome.size,
            chrome.ink.weight,
            ink,
            chrome.ink.z,
        );
    }

    /// The list's geometry exactly as `draw_dropdown` will draw it: placed,
    /// grown to the widest name it carries, and slid back inside the window.
    /// The name field and the note hang off these numbers, so they must be
    /// the same numbers, measured the same way.
    fn layout(
        &self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
    ) -> DropdownLayout {
        let anchor = self.anchor_at(chrome);
        let items = self.items();
        let mut layout = DropdownLayout::new(
            window,
            anchor,
            [chrome.touch, chrome.touch],
            fit,
            items.len(),
        );
        let size = menu_size(&layout, fit);
        let widest = items
            .iter()
            .map(|(label, _)| ctx.text_width(font, label, size, 700.0))
            .fold(0.0f32, f32::max);
        let scrollbar = if items.len() > layout.visible {
            10.0 * fit
        } else {
            0.0
        };
        layout.fit_to(window, fit, widest, scrollbar);
        layout
    }

    /// The icon a list hangs from: the disk owns the save list, the folder
    /// the load list.
    fn anchor_at(&self, chrome: &Pair) -> [f32; 2] {
        positions(chrome)[if self.stage == Stage::ChoosingLoad {
            0
        } else {
            1
        }]
    }

    fn items(&self) -> Vec<(String, String)> {
        let mut items: Vec<(String, String)> = (0..self.collection.len())
            .map(|index| {
                let name = self.collection.name(index).unwrap_or("").to_owned();
                (name.clone(), name)
            })
            .collect();
        // The last row belongs to no slot, and each list calls it what it means
        // there: the save list offers a name that does not exist yet, the load
        // list the way back to the defaults - under the very word the name row
        // uses afterwards, so what the list offers and what the panel then says
        // it is showing read the same.
        items.push(if self.stage == Stage::ChoosingLoad {
            (DEFAULT.to_owned(), DEFAULT.to_owned())
        } else {
            (NEW.to_owned(), NEW.to_owned())
        });
        // The row under the name edit belongs to the edit: the list draws no
        // text there — not the word `new`, not a slot's name — so the row and
        // the field never draw one name twice. Every reader of this list,
        // the popup and the edit's own width mirror alike, sees the same
        // blank row, which keeps the two of them measuring one box.
        if self.stage == Stage::Naming
            && let Some((label, _)) = items.get_mut(self.picked)
        {
            label.clear();
        }
        items
    }

    /// The shared body of both lists: draw, and say whether this frame's
    /// click, Escape or Enter chose the highlighted row.
    #[allow(clippy::too_many_arguments)]
    fn list(
        &mut self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
        pressed: bool,
    ) -> Option<usize> {
        let clicked = pressed && !self.opening;
        self.opening = false;
        let items = self.items();
        let place = Placement::Row(self.anchor_at(chrome), [chrome.touch, chrome.touch]);
        let response = draw_dropdown(
            ctx,
            font,
            window,
            fit,
            place,
            0.95,
            clicked,
            &items,
            self.picked,
            "",
            "PRESET",
            false,
            &mut self.scroll,
            &mut self.dragging,
        );
        if let Some(index) = response.picked {
            return Some(index);
        }
        if clicked && !response.consumed {
            self.stage = Stage::Closed;
            return None;
        }
        if ctx.key_down(KeyCode::Escape) {
            self.stage = Stage::Closed;
            return None;
        }
        if ctx.key_down(KeyCode::Enter) && !self.was_enter {
            return Some(self.picked);
        }
        None
    }

    fn choosing(
        &mut self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
        pressed: bool,
    ) {
        match self.list(ctx, font, window, fit, chrome, pressed) {
            Some(index) => self.begin_naming(index),
            None => {
                let layout = self.layout(ctx, font, window, fit, chrome);
                self.note(
                    ctx,
                    font,
                    fit,
                    layout.center[0],
                    layout.center[1] - layout.half[1] - 14.0 * fit,
                );
            }
        }
    }

    fn choosing_load(
        &mut self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
        pressed: bool,
    ) -> Option<Outcome> {
        if let Some(name) = self.confirming.clone() {
            // The question stands above the list: the list keeps showing,
            // deaf and blind, until it is answered.
            let items = self.items();
            let place = Placement::Row(self.anchor_at(chrome), [chrome.touch, chrome.touch]);
            draw_dropdown(
                ctx,
                font,
                window,
                fit,
                place,
                0.95,
                false,
                &items,
                self.picked,
                "",
                "PRESET",
                false,
                &mut self.scroll,
                &mut self.dragging,
            );
            match crate::modal::confirm(
                ctx,
                font,
                window,
                fit,
                1.3,
                &format!("Delete preset \"{name}\"?"),
                pressed,
            ) {
                Some(crate::modal::Answer::Yes) => {
                    self.confirming = None;
                    self.delete_slot(&name);
                }
                Some(crate::modal::Answer::No) => self.confirming = None,
                None => {}
            }
            return None;
        }
        let chosen = self.list(ctx, font, window, fit, chrome, pressed);
        // Delete takes the highlighted saved row, if it is one: `new` owns
        // no file entry and cannot die. A Mac keyboard's delete key answers
        // to the backspace code, so both names are accepted, and Ctrl-X —
        // the cut chord players reach for when the key above Return does
        // nothing — asks the very same question.
        let asks = ctx.key_down(KeyCode::Delete)
            || ctx.key_down(KeyCode::Backspace)
            || ((ctx.key_down(KeyCode::ControlLeft) || ctx.key_down(KeyCode::ControlRight))
                && ctx.key_down(KeyCode::KeyX));
        if chosen.is_none()
            && asks
            && let Some(name) = self.collection.name(self.picked)
        {
            self.confirming = Some(name.to_owned());
        }
        chosen.map(|index| self.pick_load(index))
    }

    /// Take a slot out of the file for good. The modal's yes is the only way
    /// here; a refused write is shown under the list like any other, and the
    /// list keeps its place as well as the rows allow.
    fn delete_slot(&mut self, name: &str) {
        self.collection.remove(name);
        self.picked = self.picked.min(self.collection.len());
        if let Err(problem) = self.collection.save(&self.file) {
            self.error = Some(problem);
        }
    }

    /// The load list's answer, row decided: a slot comes back whole, and the
    /// `new` row comes back as nothing at all — which is the panel's cue to
    /// restore its own defaults.
    fn pick_load(&mut self, index: usize) -> Outcome {
        let slot = match self.collection.name(index) {
            Some(name) => Some((name.to_owned(), self.collection.payload(index).unwrap())),
            None => None,
        };
        self.stage = Stage::Closed;
        match slot {
            Some((name, payload)) => {
                self.remember(Some(name.clone()));
                Outcome::Loaded {
                    name: Some(name),
                    payload,
                }
            }
            None => {
                self.remember(Some(DEFAULT.to_owned()));
                Outcome::Loaded {
                    name: None,
                    payload: Payload::Values(Vec::new()),
                }
            }
        }
    }

    /// Turn row `index` into the name field: `new` opens an empty buffer, a
    /// saved slot opens its own name with everything selected, so the next
    /// typed character replaces it and the next Enter keeps it.
    fn begin_naming(&mut self, index: usize) {
        self.input = TextInput::default().with_kind(InputKind::Name);
        if let Some(name) = self.collection.name(index) {
            self.input.adopt(name.to_owned());
            for _ in 0..self.input.buffer().chars().count() {
                self.input.select_left();
            }
        }
        self.input.set_focus(true);
        self.armed_enter = true;
        self.picked = index;
        self.stage = Stage::Naming;
    }

    #[allow(clippy::too_many_arguments)]
    fn run_naming(
        &mut self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        window: [f32; 2],
        fit: f32,
        chrome: &Pair,
        dt: f32,
        capture: impl FnOnce() -> Payload,
    ) -> Option<String> {
        // The list stays open behind the field, marking the row being named;
        // it answers no clicks, so a slip of the pointer can never silently
        // trade the half-typed name for another slot.
        let items = self.items();
        let at_icon = self.anchor_at(chrome);
        let place = Placement::Row(at_icon, [chrome.touch, chrome.touch]);
        draw_dropdown(
            ctx,
            font,
            window,
            fit,
            place,
            0.95,
            false,
            &items,
            self.picked,
            "",
            "PRESET",
            false,
            &mut self.scroll,
            &mut self.dragging,
        );
        let layout = self.layout(ctx, font, window, fit, chrome);
        // The list keeps the selected row on screen, and the edit inherits
        // that row's rectangle — the name the player chose is the box they
        // now type into, with nothing jumping under their hands.
        let skip = self.scroll.floor() as usize;
        let slot = self
            .picked
            .saturating_sub(skip)
            .min(layout.visible.saturating_sub(1));
        let at = [layout.item_x, layout.row_y(slot)];
        let half = [layout.item_half[0], layout.item_half[1]];
        // The edit speaks in the list's own voice: the size the rows are
        // drawn at, measured the same way, so a name being typed matches
        // the names it sits among.
        let size = menu_size(&layout, fit);
        self.draw_field_edit(ctx, font, fit, at, half, size);

        // The keys go to the field — unless the Enter that opened this field
        // is still held, which is the same press, not a commit.
        if self.armed_enter {
            if ctx.key_down(KeyCode::Enter) {
                return None;
            }
            self.armed_enter = false;
        }
        let committed = self.input.process_keys(ctx, dt);
        if committed {
            let name = self.input.buffer().trim().to_owned();
            if name.is_empty() {
                // A name is the whole of what is being asked for; an empty
                // one asks for nothing, and nothing answers with an overwrite.
                return None;
            }
            self.collection.insert(name.clone(), capture());
            return match self.collection.save(&self.file) {
                Ok(()) => {
                    self.error = None;
                    self.current = Some(name.clone());
                    self.stage = Stage::Closed;
                    Some(name)
                }
                Err(problem) => {
                    self.error = Some(problem);
                    None
                }
            };
        }
        if !self.input.focused() {
            // Escape: process_keys already dropped the focus, and the field's
            // own word for losing focus is "not what you came here for".
            self.stage = Stage::Closed;
        }
        // The note hangs outside the list, on the side away from the icon —
        // the field's own space belongs to the name now.
        let off = layout.half[1] + 14.0 * fit;
        let y = if layout.center[1] > at_icon[1] {
            layout.center[1] + off
        } else {
            layout.center[1] - off
        };
        self.note(ctx, font, fit, layout.center[0], y);
        None
    }

    /// The name field, in the chosen row's own rectangle, at the `size` the
    /// list speaks, and never larger: what does not fit the row scrolls
    /// horizontally under the caret, which is always kept inside the view.
    /// Measured prefix widths locate the caret and pick the visible run of
    /// characters, so the proportional font cannot drift the caret off the
    /// glyph it belongs to. Clicks inside are not part of the flow — the
    /// flow is Enter, and Escape, and nothing else — so no mouse routing.
    fn draw_field_edit(
        &self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        fit: f32,
        at: [f32; 2],
        half: [f32; 2],
        size: f32,
    ) {
        ctx.rectangle(at[0], at[1], half[0], half[1], PANEL, 0.96);
        let pad = 6.0 * fit;
        let left = at[0] - half[0] + pad;
        let view = (half[0] * 2.0 - 2.0 * pad).max(0.0);
        let chars: Vec<char> = self.input.buffer().chars().collect();
        let width_of = |ctx: &Context, upto: usize| -> f32 {
            let piece: String = chars[..upto.min(chars.len())].iter().collect();
            ctx.text_width(font, &piece, size, 700.0)
        };
        let text_w = width_of(ctx, chars.len());
        let caret = width_of(ctx, self.input.cursor_column());
        let scroll = caret_scroll(caret, text_w, view);
        // The visible run: the first character whose left edge the viewport
        // has not passed, up to the first one whose right edge goes beyond.
        let first = (0..chars.len())
            .find(|&k| width_of(ctx, k + 1) > scroll + 0.5)
            .unwrap_or(chars.len());
        let last = (first..chars.len())
            .find(|&k| width_of(ctx, k + 1) > scroll + view)
            .map_or(chars.len(), |k| k + 1);
        let slice: String = chars[first..last].iter().collect();
        let slice_left = left + width_of(ctx, first) - scroll;
        // `Canvas::text` centers what it draws by its visible ink; every
        // measure above is in advance. The two only agree for a string that
        // starts and ends on a glyph — and a typed name starts or ends on a
        // space at every word the player puts in it. Anchoring the raw slice
        // would therefore draw the text half a space off the caret, the
        // amount changing with every keypress, which reads exactly as text
        // jumping around under the cursor. Draw the trimmed run instead, and
        // anchor its advance box where the slice's glyphs belong on the
        // caret's grid: the slice's left edge, plus the measured lead of the
        // spaces the trim removed.
        let lead = slice.chars().take_while(|&c| c == ' ').count();
        let body = slice[lead..].trim_end();
        if !body.is_empty() {
            let body_w = ctx.text_width(font, body, size, 700.0);
            let lead_w = width_of(ctx, first + lead) - width_of(ctx, first);
            ctx.text(
                slice_left + lead_w + body_w / 2.0,
                at[1],
                font,
                body.to_owned(),
                size,
                700.0,
                TEXT,
                1.06,
            );
        }
        if self.input.blink_on() {
            let x = (left + caret - scroll).clamp(left - fit, left + view + fit);
            ctx.line(
                x,
                at[1] + half[1] - 3.0 * fit,
                x,
                at[1] - half[1] + 3.0 * fit,
                GREEN,
                fit,
                1.06,
            );
        }
    }

    /// Why the list is empty, or why the last Enter was refused — under the
    /// popup in the player's way, in the field's own quiet colour.
    fn note(&self, ctx: &mut Context, font: &Arc<[u8]>, fit: f32, x: f32, y: f32) {
        if let Some(problem) = &self.error {
            ctx.text(
                x,
                y,
                font,
                problem.chars().take(64).collect::<String>(),
                10.0 * fit,
                700.0,
                MUTED,
                1.06,
            );
        }
    }
}

/// One picture with the name it is shown by. `None` is the panel's factory
/// state, which belongs to no slot.
#[derive(Clone, Debug)]
struct Snapshot {
    name: Option<String>,
    payload: Payload,
}

/// The A/B comparison: one remembered picture — the one the panel **gave
/// up** — and the temporary step onto it. A transition creates the memory:
/// a load calls [`Compare::replaced`] with the picture the controls held as
/// it happened, and the first edit after a settle writes down the untouched
/// picture it walks away from. So on A, loading B remembers A; editing the
/// settled A remembers A and makes the edited version the current picture.
/// Space steps onto the memory; Escape steps back off it, keeping it for
/// the next step; Enter settles it as the current picture and ends the
/// comparison, and a save settles the panel out from under it.
#[derive(Clone, Debug, Default)]
pub struct Compare {
    /// The picture the panel gave up at the last transition, carrying
    /// whatever was edited while it was the picture being shown.
    last: Option<Snapshot>,
    /// The current picture, captured the moment the comparison stepped onto
    /// the remembered one. Present exactly while the remembered picture is
    /// the one on the controls — its presence *is* the comparison.
    preview: Option<Snapshot>,
}

impl Compare {
    /// A transition just happened: `previous` is the picture the controls
    /// held as it happened, and it becomes the remembered one.
    pub fn replaced(&mut self, previous: Option<String>, payload: impl Into<Payload>) {
        self.last = Some(Snapshot {
            name: previous,
            payload: payload.into(),
        });
        self.preview = None;
    }

    /// The panel settled — a save was made, or a shown picture was committed:
    /// the current picture is the kept one now, nothing was given up, and
    /// there is nothing to step back to until the next transition.
    pub fn settled(&mut self) {
        self.last = None;
        self.preview = None;
    }

    /// There is a remembered picture to step back to.
    pub fn anchored(&self) -> bool {
        self.last.is_some()
    }

    /// The comparison is on: the remembered picture is the one on the
    /// controls, on loan from the last transition.
    pub fn comparing(&self) -> bool {
        self.preview.is_some()
    }

    /// The remembered picture is the one being shown — the name row's
    /// question, and the same fact as [`Compare::comparing`] from the row's
    /// side of the house.
    pub fn showing_b(&self) -> bool {
        self.comparing()
    }

    /// Space. Answers with the picture to put on the controls: onto the
    /// remembered one, taking the current one along for the step; then back
    /// off it, leaving whatever was edited while it was shown on the side
    /// the edits were made on. `None` when there is nothing remembered — a
    /// panel that has given up nothing since it settled has nothing to see.
    pub fn toggle(&mut self, current: Option<String>, live: impl Into<Payload>) -> Option<Payload> {
        if let Some(home) = self.preview.take() {
            if let Some(kept) = self.last.as_mut() {
                kept.payload = live.into();
            }
            Some(home.payload)
        } else {
            let kept = self.last.as_ref()?;
            self.preview = Some(Snapshot {
                name: current,
                payload: live.into(),
            });
            Some(kept.payload.clone())
        }
    }

    /// Enter while the remembered picture is shown: it becomes the current
    /// one and the comparison settles on it — the same contract as arriving
    /// at a picture by load, so the panel clears its undo stack and stores
    /// the name. Answers with the name carried by the shown picture, or
    /// `None` when no step was on.
    pub fn commit(&mut self) -> Option<Option<String>> {
        self.preview.take()?;
        Some(self.last.take()?.name)
    }

    /// Escape: the current picture goes back on the controls and the
    /// memory **remembers** — Escape is a way back, not a way out. Edits
    /// made while the memory was shown stay on it, exactly as with Space.
    /// Answers with the picture to restore, or `None` when no step was on.
    /// Only a transition replaces the memory, and only a settle — [`Compare::commit`]
    /// or [`Compare::settled`] — ends it.
    pub fn escape(&mut self, live: impl Into<Payload>) -> Option<Payload> {
        let home = self.preview.take()?;
        if let Some(kept) = self.last.as_mut() {
            kept.payload = live.into();
        }
        Some(home.payload)
    }

    /// The two names for the name row while the memory is shown — the
    /// current side first, the remembered side second — sides belonging to
    /// no slot worded by the module as [`LIVE`].
    pub fn sides(&self) -> Option<(&str, &str)> {
        let current = self.preview.as_ref()?;
        let kept = self.last.as_ref()?;
        Some((
            current.name.as_deref().unwrap_or(LIVE),
            kept.name.as_deref().unwrap_or(LIVE),
        ))
    }
}

/// The preset name's row at the given `size`: text ending flush with `right`
/// — the current name alone, or, while comparing, both names with `" / "`
/// between them and the side not on the controls dimmed. What does not fit
/// between `left` and `right` is shortened with `...`.
#[allow(clippy::too_many_arguments)]
pub fn draw_name(
    ctx: &mut Context,
    font: &Arc<[u8]>,
    left: f32,
    right: f32,
    y: f32,
    z: f32,
    size: f32,
    current: &str,
    sides: Option<(&str, &str)>,
    showing_b: bool,
) {
    const DOTS: &str = "...";
    let room = (right - left).max(0.0);
    let width = |ctx: &Context, text: &str| ctx.text_width(font, text, size, 700.0);
    let ellipsis = |ctx: &Context, text: &str, room: f32| -> String {
        ellipsize(
            &mut |t, s| ctx.text_width(font, t, s, 700.0),
            text,
            size,
            room,
        )
    };
    let parts: Vec<(String, Color)> = match sides {
        None => vec![(ellipsis(ctx, current, room), TEXT)],
        Some((a, b)) => {
            let mut a = a.to_owned();
            let mut b = b.to_owned();
            // Shave whichever name is longer until the line fits; each step
            // can only shorten, and a name already ended in dots has nothing
            // left to give.
            for _ in 0..(a.chars().count() + b.chars().count() + 2) {
                let sep = width(ctx, " / ");
                let line = width(ctx, &a) + sep + width(ctx, &b);
                if line <= room || (a.ends_with(DOTS) && b.ends_with(DOTS)) {
                    break;
                }
                if width(ctx, &a) >= width(ctx, &b) {
                    a = ellipsis(ctx, &a, (room - sep - width(ctx, &b)).max(0.0));
                } else {
                    b = ellipsis(ctx, &b, (room - sep - width(ctx, &a)).max(0.0));
                }
            }
            vec![
                (a, if showing_b { MUTED } else { TEXT }),
                (" / ".to_owned(), MUTED),
                (b, if showing_b { TEXT } else { MUTED }),
            ]
        }
    };
    // Right-align the line: its last character ends where the load icon's
    // margin begins, because that is the boundary the eye measures against.
    let mut x = right;
    for (text, ink) in parts {
        let w = width(ctx, &text);
        x -= w / 2.0;
        ctx.text(x, y, font, text, size, 700.0, ink, z);
        x -= w / 2.0;
    }
}

/// The line editor's viewport: how far the text gives so the caret at
/// `caret` stays inside a view `view` wide. Nothing moves while the whole
/// name fits; scrolling starts at the right edge and never runs past the
/// text's end, and walking back left pulls the view along.
fn caret_scroll(caret: f32, text_w: f32, view: f32) -> f32 {
    let overflow = (text_w - view).max(0.0);
    if overflow <= 0.0 {
        return 0.0;
    }
    (caret - view).clamp(0.0, overflow).min(caret)
}

/// `text`, measured at `size` by `measure`, shortened to fit `room` with a
/// trailing `...`; if nothing but the dots fits, just the dots. A measurement
/// function, so a test with no window can answer in monospace and still be
/// believed.
pub fn ellipsize(
    measure: &mut dyn FnMut(&str, f32) -> f32,
    text: &str,
    size: f32,
    room: f32,
) -> String {
    if text.is_empty() || measure(text, size) <= room {
        return text.to_owned();
    }
    let mut kept = text.chars().count();
    while kept > 0 {
        kept -= 1;
        let mut short: String = text.chars().take(kept).collect();
        short.push_str("...");
        if measure(&short, size) <= room {
            return short;
        }
    }
    "...".to_owned()
}

/// Centres of Load and Save, immediately left of Undo and Redo.
pub fn positions(history: &Pair) -> [[f32; 2]; 2] {
    [
        [history.at[0] - 2.0 * history.pitch, history.at[1]],
        [history.at[0] - history.pitch, history.at[1]],
    ]
}

/// Show the proposed folder-open and disk icons, disabled until preset
/// behaviour is defined. These deliberately have no hover or click response:
/// a panel that wired [`Saver::chrome`] stops calling this.
pub fn draw_pending(ctx: &mut Context, icons: &Arc<[u8]>, history: &Pair) {
    for (at, glyph) in positions(history)
        .into_iter()
        .zip([ICON_PRESET_LOAD, ICON_PRESET_SAVE])
    {
        ctx.text(
            at[0],
            at[1],
            icons,
            glyph,
            history.size,
            history.ink.weight,
            history.ink.empty,
            history.ink.z,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::buttons::Ink;

    fn pair() -> Pair {
        let mut pair = Pair::toolbar([0.0, 0.0], Ink::default());
        pair.pitch = 30.0;
        pair.touch = 14.0;
        pair
    }

    fn scratch(tag: &str) -> PathBuf {
        frost::scratch::claim(tag)
    }

    fn two_slots() -> Collection {
        let mut collection = Collection::default();
        collection.insert("warm".into(), vec![("a".into(), 1.0)]);
        collection.insert("bright".into(), vec![("a".into(), 2.0)]);
        collection
    }

    #[test]
    fn each_icon_answers_only_inside_its_own_box() {
        let chrome = pair();
        let [load, save] = positions(&chrome);
        assert!(Saver::save_hit(&chrome, save));
        assert!(Saver::save_hit(&chrome, [save[0] + 14.0, save[1] + 14.0]));
        assert!(!Saver::save_hit(&chrome, [save[0] + 14.1, save[1]]));
        // The folder is not the disk's box, at any distance under the pitch.
        assert!(!Saver::save_hit(&chrome, load));
        assert!(Saver::load_hit(&chrome, load));
        assert!(!Saver::load_hit(&chrome, save));
    }

    #[test]
    fn an_absent_file_is_an_empty_collection_with_no_complaint() {
        let path = scratch("absent").join("missing-presets.ron");
        let (collection, problem) = Collection::load(&path);
        assert!(collection.is_empty());
        assert!(problem.is_none());
    }

    #[test]
    fn a_broken_file_speaks_up_and_reads_as_empty() {
        let dir = scratch("broken");
        let path = dir.join("broken-presets.ron");
        std::fs::write(&path, "this is not a collection at all").unwrap();
        let (collection, problem) = Collection::load(&path);
        assert!(collection.is_empty());
        assert!(
            problem.is_some(),
            "an unreadable file must not read as a silent empty list"
        );
    }

    #[test]
    fn a_saved_name_replaces_in_place_and_a_new_one_appends() {
        let dir = scratch("insert");
        let path = dir.join("insert-presets.ron");
        let mut collection = Collection::default();
        collection.insert("first".into(), vec![("a".into(), 1.0)]);
        collection.insert("second".into(), vec![("a".into(), 2.0)]);
        collection.insert("first".into(), vec![("a".into(), 3.0)]);
        collection.save(&path).unwrap();
        let (again, problem) = Collection::load(&path);
        assert!(problem.is_none());
        assert_eq!(again, collection);
        assert_eq!(again.name(0), Some("first"));
        assert_eq!(again.index_of("second"), Some(1));
        // The replaced slot kept its place, and the file kept the values it
        // was replaced with — not the ones it was first saved with.
        assert_eq!(again.slots[0].values, vec![("a".into(), 3.0)]);
    }

    #[test]
    fn the_new_row_is_always_last_and_starts_untitled() {
        let dir = scratch("picked");
        let path = dir.join("picked-presets.ron");
        two_slots().save(&path).unwrap();

        // A panel that has never saved opens on `new` — and on an empty file
        // that is the same answer: index == len(), no selection into the list.
        let mut saver = Saver::at(path.clone());
        saver.open();
        assert_eq!(saver.picked(), 2);
        assert_eq!(saver.collection.name(saver.picked()), None);

        // The remembered current slot is the selection instead, and a slot
        // that has gone missing falls back to `new` rather than to nowhere.
        saver.remember(Some("bright".into()));
        saver.open();
        assert_eq!(saver.picked(), 1);
        saver.remember(Some("deleted".into()));
        saver.open();
        assert_eq!(saver.picked(), saver.collection.len());

        // An empty file with no history: `new` is selected because it is the
        // only row there is.
        let mut blank = Saver::at(scratch("picked").join("never-saved.ron"));
        blank.open();
        assert_eq!(blank.picked(), 0);
        assert_eq!(blank.collection.len() + 1, 1);
    }

    #[test]
    fn a_deleted_slot_leaves_the_file_and_keeps_the_others_in_order() {
        let path = scratch("delete").join("file.ron");
        let mut collection = Collection::default();
        collection.insert("first".into(), vec![("a".into(), 1.0)]);
        collection.insert("second".into(), vec![("a".into(), 2.0)]);
        collection.insert("third".into(), vec![("a".into(), 3.0)]);
        collection.save(&path).unwrap();

        let mut saver = Saver::at(path.clone());
        saver.read_file();
        saver.delete_slot("second");

        let (again, problem) = Collection::load(&path);
        assert!(problem.is_none());
        assert_eq!(again.name(0), Some("first"));
        assert_eq!(again.name(1), Some("third"), "the player's order stands");
        assert_eq!(again.index_of("second"), None);
        // Deleting what was never there is a no, answered without ceremony.
        assert!(!collection.remove("never"));
        // And the list's place survives the row under it vanishing.
        saver.picked = saver.collection.len() + 4;
        saver.delete_slot("third");
        assert_eq!(saver.picked, saver.collection.len());
    }

    #[test]
    fn the_naming_row_goes_blank_in_the_list() {
        let mut saver = Saver::at(scratch("blank").join("blank-presets.ron"));
        saver.collection = two_slots();
        saver.picked = 1;
        // Choosing it for naming takes its word away from the list...
        saver.stage = Stage::Naming;
        assert_eq!(saver.items()[1].0, "");
        // ...while every other stage still shows it whole.
        saver.stage = Stage::Choosing;
        assert_eq!(saver.items()[1].0, "bright");
    }

    #[test]
    fn the_load_list_opens_where_the_eye_expects() {
        let path = scratch("load-picked").join("loaded.ron");
        two_slots().save(&path).unwrap();

        // A current slot opens highlighted; no current opens on the first
        // slot, and an empty file on `new` — its only row.
        let mut saver = Saver::at(path.clone());
        saver.open_load();
        assert_eq!(saver.picked(), 0);
        saver.remember(Some("bright".into()));
        saver.open_load();
        assert_eq!(saver.picked(), 1);
        let mut blank = Saver::at(scratch("load-picked").join("empty.ron"));
        blank.open_load();
        assert_eq!(blank.picked(), 0);
        assert!(blank.active());
    }

    #[test]
    fn a_loaded_row_comes_back_whole_and_the_default_comes_back_as_nothing() {
        let path = scratch("pick-load").join("file.ron");
        two_slots().save(&path).unwrap();
        let mut saver = Saver::at(path);
        saver.open_load();

        let loaded = saver.pick_load(1);
        match loaded {
            Outcome::Loaded {
                name: Some(name),
                payload,
            } => {
                assert_eq!(name, "bright");
                assert_eq!(payload, Payload::Values(vec![("a".into(), 2.0)]));
            }
            _ => panic!("a named row must come back named and full"),
        }
        assert!(
            !saver.active(),
            "the list closes the moment its answer lands"
        );
        assert_eq!(saver.current.as_deref(), Some("bright"));

        saver.open_load();
        match saver.pick_load(saver.collection.len()) {
            Outcome::Loaded { name, payload } => {
                assert_eq!(name, None, "the Default row carries no slot's identity");
                assert!(
                    matches!(&payload, Payload::Values(values) if values.is_empty()),
                    "the Default row carries no slot's numbers"
                );
            }
            _ => panic!("the Default row must read as the panel's own defaults"),
        }
        // And the panel is left saying so in the name row.
        assert_eq!(saver.current.as_deref(), Some(DEFAULT));
    }

    #[test]
    fn a_document_slot_round_trips_beside_the_numbers() {
        // The rack's picture is a whole document, and it lives in the same
        // flat list as every parameter snapshot — one file, both tongues,
        // each slot answering in the one it was saved in.
        let path = scratch("text-slot").join("mixed.ron");
        let mut collection = two_slots();
        collection.insert("rack".into(), "( plugins: [] )".to_owned());
        collection.save(&path).unwrap();
        let (again, problem) = Collection::load(&path);
        assert!(problem.is_none());
        assert_eq!(again.len(), 3);
        assert_eq!(
            again.payload(2),
            Some(Payload::Text("( plugins: [] )".to_owned()))
        );
        assert_eq!(
            again.payload(0),
            Some(Payload::Values(vec![("a".into(), 1.0)]))
        );
        // Renaming the document over a number slot speaks it over in place:
        // one slot holds one tongue, not leftovers of both.
        let mut swapped = again.clone();
        swapped.insert("warm".into(), "( plugins: [x] )".to_owned());
        assert_eq!(
            swapped.payload(0),
            Some(Payload::Text("( plugins: [x] )".to_owned()))
        );
    }

    #[test]
    fn number_only_files_keep_their_old_bytes_and_old_files_still_read() {
        // Both halves of the file law: a family that shipped values-only
        // files must keep shipping byte-compatible ones, and every file
        // written before documents existed must keep loading.
        let path = scratch("compat").join("old.ron");
        std::fs::write(
            &path,
            "( slots: [ ( name: \"legacy\", values: [(\"a\", 1.0)] ) ] )",
        )
        .unwrap();
        let (again, problem) = Collection::load(&path);
        assert!(
            problem.is_none(),
            "the old shape must still read: {problem:?}"
        );
        assert_eq!(
            again.payload(0),
            Some(Payload::Values(vec![("a".into(), 1.0)]))
        );
        // And writing a values-only file adds no vocabulary the old reader
        // would trip over: no `text` field appears in it at all.
        let written = scratch("compat").join("new.ron");
        two_slots().save(&written).unwrap();
        let text = std::fs::read_to_string(&written).unwrap();
        assert!(
            !text.contains("text"),
            "a numbers-only file must not acquire document vocabulary:\n{text}"
        );
    }

    #[test]
    fn the_list_names_every_slot_and_ends_with_new() {
        let mut saver = Saver::at(scratch("items").join("items-presets.ron"));
        saver.collection = two_slots();
        let items = saver.items();
        assert_eq!(
            items,
            vec![
                ("warm".to_owned(), "warm".to_owned()),
                ("bright".to_owned(), "bright".to_owned()),
                (NEW.to_owned(), NEW.to_owned())
            ]
        );
        // The same last row, called what it means where it is being asked: the
        // save list's row invites a name that does not exist yet, the load list
        // is the way back - and it is labelled with the very word the name row
        // uses once the panel gets there, so offer and answer read alike.
        saver.stage = Stage::ChoosingLoad;
        assert_eq!(
            saver.items().last().map(|row| row.0.as_str()),
            Some(DEFAULT)
        );
    }

    #[test]
    fn the_comparison_recalls_the_picture_the_panel_gave_up() {
        let mut ab = Compare::default();
        // Nothing given up yet: Space says nothing and changes nothing.
        assert_eq!(
            ab.toggle(Some("live".into()), vec![("a".into(), 0.0)]),
            None
        );
        assert!(!ab.comparing());

        // The panel stood on A ("warm") and loaded B ("bright"): A is the
        // remembered picture. Space steps onto it; the name row shows both.
        ab.replaced(Some("warm".into()), vec![("a".into(), 1.0)]);
        assert_eq!(
            ab.toggle(Some("bright".into()), vec![("a".into(), 2.0)]),
            Some(Payload::Values(vec![("a".into(), 1.0)])),
            "the space activates the last picture, B notwithstanding"
        );
        assert!(ab.showing_b());
        assert_eq!(ab.sides(), Some(("bright", "warm")));

        // Tweak while A is shown, then step home: B comes back untouched and
        // the tweak stays on A for the next step.
        assert_eq!(
            ab.toggle(Some("bright".into()), vec![("a".into(), 9.0)]),
            Some(Payload::Values(vec![("a".into(), 2.0)])),
            "home is the current picture, not the saved file"
        );
        assert!(!ab.comparing());
        assert_eq!(
            ab.toggle(Some("bright".into()), vec![("a".into(), 2.0)]),
            Some(Payload::Values(vec![("a".into(), 9.0)])),
            "the remembered picture kept what was edited while it was shown"
        );

        // Escape means restore — and the memory remains: a way back to the
        // current picture, not a way out of remembering A.
        let home = ab.escape(vec![("a".into(), 9.0)]);
        assert_eq!(home, Some(Payload::Values(vec![("a".into(), 2.0)])));
        assert!(!ab.comparing());
        assert!(ab.anchored(), "escape keeps the memory for the next step");
        assert_eq!(
            ab.escape(vec![]),
            None,
            "a second Escape has nothing to undo"
        );
        assert_eq!(
            ab.toggle(Some("bright".into()), vec![("a".into(), 2.0)]),
            Some(Payload::Values(vec![("a".into(), 9.0)])),
            "the memory, edits and all, survived the escape"
        );

        // Only settling ends it: Enter on the shown picture...
        ab.commit();
        assert_eq!(
            ab.toggle(Some("bright".into()), vec![("a".into(), 9.0)]),
            None
        );
    }

    #[test]
    fn enter_settles_the_shown_picture_as_the_current_one() {
        let mut ab = Compare::default();
        ab.replaced(Some("warm".into()), vec![("a".into(), 1.0)]);
        ab.toggle(Some("bright".into()), vec![("a".into(), 2.0)]);
        // Enter on the shown A: A stays current under A's own name, and the
        // comparison is settled — nothing remembered, nothing pending.
        assert_eq!(ab.commit(), Some(Some("warm".into())));
        assert!(!ab.comparing());
        assert!(!ab.anchored());
        assert_eq!(ab.commit(), None, "a second Enter has nothing to settle");

        // A save settles the panel the same way: the kept picture is now the
        // current one and the previous memory ends with the save.
        let mut ab = Compare::default();
        ab.replaced(Some("warm".into()), vec![("a".into(), 1.0)]);
        ab.settled();
        assert!(!ab.anchored());
        assert_eq!(
            ab.toggle(Some("warm".into()), vec![("a".into(), 1.0)]),
            None
        );
    }

    #[test]
    fn an_edit_too_long_for_its_row_scrolls_instead_of_growing() {
        // A viewport 20 wide over text 40 wide: nothing moves until the
        // caret passes the edge, then the text gives exactly the overshoot.
        assert_eq!(caret_scroll(4.0, 10.0, 20.0), 0.0, "a name that fits");
        assert_eq!(
            caret_scroll(25.0, 40.0, 20.0),
            5.0,
            "the caret passes the edge"
        );
        assert_eq!(
            caret_scroll(38.0, 40.0, 20.0),
            18.0,
            "to the end, never past it"
        );
        assert_eq!(
            caret_scroll(2.0, 40.0, 20.0),
            0.0,
            "walking home pulls the view back"
        );
        assert_eq!(
            caret_scroll(0.0, 0.0, 0.0),
            0.0,
            "nothing to see, nothing to scroll"
        );
    }

    #[test]
    fn names_that_do_not_fit_end_in_dots() {
        // The family's own estimate: 0.6 em per character.
        let mut mono = |text: &str, size: f32| 0.6 * size * text.chars().count() as f32;
        assert_eq!(ellipsize(&mut mono, "warm", 12.0, 100.0), "warm");
        // room for 6 characters at 12 px: 43.2 — "wa..." (5) fits, "war..." (6)
        // is 43.2 exactly and fits too, so it stays.
        assert_eq!(ellipsize(&mut mono, "warm tape", 12.0, 43.2), "war...");
        assert_eq!(ellipsize(&mut mono, "warm tape", 12.0, 10.0), "...");
        assert_eq!(ellipsize(&mut mono, "", 12.0, 0.0), "");
    }
}
