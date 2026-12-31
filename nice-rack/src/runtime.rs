//! Main-thread lifecycle controller. Device transport and DSP are separate owners.
mod retirement;
use crate::{
    Settings,
    routing::{
        Channels, Connection, NodeId, NodeKind, RackGraph,
        audio::{MASTER_WIRE_KEY, card_wire_key},
    },
};
use crossbeam::channel::{Receiver, Sender, bounded};
use nice_clap_host::{Binding, Entry, LiveAudio, LiveSession, LiveStatus};
use nice_common::OutputChannels;
use nice_common::audio_io::{DeviceStreams, Endpoints, Graph, GraphHandle};
use nice_common::true_peak::TruePeak;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// How many frames the engine's buffers are cut for, and therefore the most the
/// rack will ever hand a chain in one call. A caller with longer blocks is split
/// up by [`crate::body`] rather than refused: the engine's `PreparedRack` answers
/// a block longer than this with an error, and a chain that comes down because its
/// caller is normally organised is a worse answer than a loop.
pub(crate) const BLOCK: usize = 1024;
#[derive(Clone)]
pub struct Card {
    /// Shared authoritative routing, retained across roster edits and undo.
    pub routing: Option<Arc<crate::layout::Flow>>,
    pub id: NodeId,
    pub stage: u64,
    /// Which branch of its stage this card chains along, keyed by the branch's
    /// first card. `None` means the card stands on its own branch — the shape
    /// every card had before chains existed, so a saved rack that never names
    /// a branch still lays out and wires exactly as it did.
    pub branch: Option<u64>,
    /// The columns this card's lane runs between, as `(start, end)`: the
    /// split the lane leaves and the join it returns to. `None` is the shape
    /// every lane had before local forks meant — the card runs the whole
    /// stage, from its left edge to its right — so a saved rack that never
    /// names a span still lays out and wires exactly as it did.
    pub span: Option<(u64, u64)>,
    pub name: String,
    pub details: nice_clap_host::Descriptor,
    pub path: PathBuf,
    pub binding: Binding,
    pub inputs: Channels,
    pub outputs: Channels,
}
impl Card {
    pub fn new(
        id: NodeId,
        path: PathBuf,
        entry: Entry,
        class: String,
        name: String,
        want: Option<Channels>,
    ) -> Result<Self, String> {
        let details = entry
            .descriptors()?
            .into_iter()
            .find(|d| d.id == class)
            .ok_or("Plugin class not found")?;
        // The card takes the width the rack aims it at, when the plugin
        // has a bus of that width to put on; when it has none, the card
        // reports its own default and whoever aimed at a different wire
        // hears the conflict in words instead of hooking up an unhookable
        // card. `None` — the card nobody aimed — is the default bus every
        // card wore before drops carried aims.
        let (inputs, outputs) = entry.main_channels_taking(&class, want)?;
        Ok(Self {
            routing: None,
            id,
            stage: id.0,
            branch: None,
            span: None,
            name,
            details,
            path,
            binding: Binding { entry, class },
            inputs,
            outputs,
        })
    }
    /// Asks this card to wear another bus: the same question the rack puts to
    /// a card arriving from outside, put to one it already owns. A card is
    /// dragged off one wire and onto another, and the wire it lands on carries
    /// a width, so the plugin is asked to put that width on through its own
    /// config list. The card reports what it ended up wearing: a plugin with no
    /// config of that width keeps the one it had, and the graph is the one that
    /// says whether that fits where the card was dragged to.
    pub fn take_width(&mut self, want: Channels) -> (Channels, Channels) {
        if let Ok((inputs, outputs)) = self
            .binding
            .entry
            .main_channels_taking(&self.binding.class, Some(want))
        {
            self.inputs = inputs;
            self.outputs = outputs;
        }
        (self.inputs, self.outputs)
    }
    /// Asks this card to wear a named pair of buses: the question
    /// [`Card::take_width`] asks of one width, put to both ends at once. A rack
    /// inside a rack publishes its jacks apart — one channel in and two out is a
    /// shape it can offer and no single width names — so following it needs the
    /// pair asked as a pair, a config whose input *and* output are the widths
    /// named. A card whose plugin has no such pairing keeps the buses it had,
    /// exactly as the one-ended door answers, and it is the plan — never this
    /// card — that says whether what it ended up wearing fits where it stands.
    pub fn take_pair(&mut self, want_in: Channels, want_out: Channels) -> (Channels, Channels) {
        if let Ok((inputs, outputs)) =
            self.binding
                .entry
                .main_channels_at(&self.binding.class, want_in, want_out)
        {
            self.inputs = inputs;
            self.outputs = outputs;
        }
        (self.inputs, self.outputs)
    }
}
/// One lane of a stage: its cards in chain order, and the columns it runs
/// between. `start` is the split its wire leaves and `end` the join it
/// returns to; `(0, the stage's width)` is the shape every lane had before
/// local forks meant, which is also what a card with no span of its own
/// reads as — so a saved rack that never names a span lays out, wires and
/// draws exactly as it did.
#[derive(Clone)]
pub struct Branch<'a> {
    pub cards: Vec<&'a Card>,
    pub start: usize,
    pub end: usize,
}
/// The rack's cards, grouped the way the wiring is built: a left-to-right
/// series of stages, each stage a set of lanes fed from the stage's wires,
/// each lane a serial chain of one or more cards running between two of the
/// stage's column boundaries.
///
/// Cards are grouped by consecutive equal `stage` values, exactly as stages
/// have always grouped; within a stage, consecutive cards sharing a `branch`
/// key chain into one lane, and a `None` key is always a lane of one. A
/// lane's span comes from its cards when every card of the lane carries the
/// same one — spans live on the cards, immune to the renumbering a stage
/// rename works on keys — and a lane whose cards disagree, or name nothing,
/// runs the whole stage like always.
pub fn branches(cards: &[Card]) -> Vec<Vec<Branch<'_>>> {
    let mut grouped: Vec<Vec<Vec<&Card>>> = Vec::new();
    for card in cards {
        let Some(stage) = grouped
            .last_mut()
            .filter(|stage| stage[0][0].stage == card.stage)
        else {
            grouped.push(vec![vec![card]]);
            continue;
        };
        if card.branch.is_some()
            && stage
                .last()
                .is_some_and(|branch| branch[0].branch == card.branch)
        {
            stage.last_mut().unwrap().push(card);
        } else {
            stage.push(vec![card]);
        }
    }
    grouped
        .into_iter()
        .map(|stage| {
            let width = stage.iter().map(Vec::len).max().unwrap_or(1);
            stage
                .into_iter()
                .map(|cards| {
                    let named = cards
                        .iter()
                        .map(|card| card.span)
                        .collect::<Option<Vec<_>>>();
                    let (start, end) = match named {
                        Some(spans) if spans.windows(2).all(|pair| pair[0] == pair[1]) => {
                            let (start, end) = spans[0];
                            (start as usize, end as usize)
                        }
                        _ => (0, width),
                    };
                    let lane = crate::layout::Lane::spanning(start, end, cards);
                    Branch {
                        cards: lane.chain,
                        start: lane.start,
                        end: lane.end,
                    }
                })
                .collect()
        })
        .collect()
}
/// Read the authoritative expression, importing old stage/lane files once.
pub fn flow(cards: &[Card]) -> Result<crate::layout::Flow, String> {
    if let Some(root) = cards.iter().find_map(|card| card.routing.as_ref()) {
        return root.roster(&cards.iter().map(|card| card.id.0).collect::<Vec<_>>());
    }
    let lanes = branches(cards)
        .iter()
        .map(|stage| {
            stage
                .iter()
                .map(|lane| crate::layout::Lane {
                    start: lane.start,
                    end: lane.end,
                    chain: lane.cards.iter().map(|card| card.id).collect(),
                })
                .collect()
        })
        .collect::<Vec<_>>();
    crate::layout::Flow::from_lanes(&lanes)
}
/// One card's seat in the rack: the card, its stage's key (the head of the
/// stage's first lane), its branch's head when a lane chains more than one
/// card, and its lane's span when the lane does not run the stage's whole width.
type Seat = (NodeId, u64, Option<u64>, Option<(u64, u64)>);
/// The seats an expression assigns its cards, listed as the expression reads:
/// stage by stage, left to right. This is what makes the card list a fact
/// rather than a claim, because every consumer that walks cards in list order
/// (the walk that acknowledges a clip, the stack that lays render meters, the
/// canvas that lays cards out) then walks the signal in the order it actually
/// flows.
fn flow_seats(root: &crate::layout::Flow) -> Result<Vec<Seat>, String> {
    root.validate()?;
    let mut seats = Vec::new();
    for stage in root.lanes() {
        let key = stage[0].chain[0].0;
        let width = stage.iter().map(|lane| lane.end).max().unwrap_or(1);
        for lane in stage {
            let branch = (lane.chain.len() > 1).then_some(lane.chain[0].0);
            let span = (lane.start != 0 || lane.end != width)
                .then_some((lane.start as u64, lane.end as u64));
            for id in lane.chain {
                seats.push((id, key, branch, span));
            }
        }
    }
    Ok(seats)
}
/// Make the card list say what the expression says: same order, same stage
/// keys, same branches and spans. A saved file holds the rack's wiring twice
/// — as this list and as the expression — and the two agree only because every
/// edit on screen passes through here; a file repaired by hand is free to hold
/// them as a contradiction, and a rack that trusted both would walk clicks in
/// one order and run sound in the other.
pub(crate) fn arrange_flow(
    cards: Vec<Card>,
    root: crate::layout::Flow,
) -> Result<Vec<Card>, String> {
    let seats = flow_seats(&root)?;
    let shared = Arc::new(root);
    let mut cards = cards
        .into_iter()
        .map(|card| (card.id, card))
        .collect::<BTreeMap<_, _>>();
    let mut result = Vec::new();
    for (id, stage, branch, span) in seats {
        let mut card = cards
            .remove(&id)
            .ok_or("Routing refers to a missing plugin")?;
        card.routing = Some(shared.clone());
        card.stage = stage;
        card.branch = branch;
        card.span = span;
        result.push(card);
    }
    if !cards.is_empty() {
        return Err("Routing omitted a plugin".into());
    }
    Ok(result)
}
/// The seat a drop takes when there is nothing to place the card against: a
/// card alone in a rack has no other card to be moved next to, and a drop
/// aimed at either of the rack's own ends means the same thing there — the
/// plugin becomes the whole chain.
fn solo_seat(mut ids: impl Iterator<Item = NodeId>, moving: NodeId) -> Option<crate::layout::Flow> {
    match (ids.next(), ids.next()) {
        (Some(id), None) if id == moving => Some(crate::layout::Flow::series(vec![
            crate::layout::Flow::plugin(moving.0),
        ])),
        _ => None,
    }
}
pub fn arrange(
    cards: Vec<Card>,
    moving: NodeId,
    target: crate::layout::Target,
) -> Result<Vec<Card>, String> {
    if let Some(root) = solo_seat(cards.iter().map(|card| card.id), moving) {
        return arrange_flow(cards, root);
    }
    let root = flow(&cards)?.edit_scoped(
        crate::layout::Edit::Move {
            id: moving.0,
            target: target.card.0,
            placement: target.side.into(),
        },
        target.scope,
    )?;
    arrange_flow(cards, root)
}
/// One stage's worth of card shapes: lanes top lane down, each lane a serial
/// chain of `(id, inputs, outputs)` running between the lane's own two
/// column boundaries. `plan` works on these rather than on loaded plugins,
/// so the width arithmetic stays witnessable.
type StagePlan = Vec<crate::layout::Lane<(NodeId, Channels, Channels)>>;

/// The rack's two ends, as the device settings describe them.
///
/// The rack used to carry a convention at its ends — stereo in, stereo out —
/// whatever the sound card had been told to do. These are those same two
/// numbers read off the settings instead, so the canvas can show what the
/// device actually delivers: a rack fed by one capture channel is one channel
/// wide at the `IN` jack, and a rack whose playback side names a single
/// destination is one channel wide at the `OUT` jack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Route {
    /// Width the device hands the rack.
    pub input: Channels,
    /// Rate the capture runs at, once the settings carry one.
    pub input_rate: Option<f32>,
    /// Width the rack has to hand the device.
    pub output: Channels,
    /// Rate the playback side runs at, which may differ from the capture's.
    pub output_rate: Option<f32>,
}

impl Default for Route {
    /// A rack with no device settled yet: one channel coming, stereo going,
    /// no rate answered on either side. A live rack replaces it from settings.
    fn default() -> Self {
        Self {
            input: Channels::Mono,
            input_rate: None,
            output: Channels::Stereo,
            output_rate: None,
        }
    }
}

impl Route {
    /// The rack's ends as `settings` spells them. A rate stays `None` until
    /// the settings answer it, which is what the canvas prints as no route.
    pub fn of(settings: &Settings) -> Self {
        // A jack client names its playback destinations one at a time, so a
        // named right-hand destination is the only thing that makes its rack
        // output two channels wide. Every other backend picks a device and a
        // channel route, and a route naming two channels is a stereo output.
        let output = if settings.backend.as_deref() == Some("jack") {
            if settings.jack_output_right.is_some() {
                Channels::Stereo
            } else {
                Channels::Mono
            }
        } else {
            match settings.output_channels {
                Some(OutputChannels::Stereo(_)) => Channels::Stereo,
                Some(OutputChannels::Mono(_)) => Channels::Mono,
                // Nothing chosen yet: the transport still carries a stereo
                // frame to wherever the device ends up.
                None => Channels::Stereo,
            }
        };
        Self {
            // One capture channel is selected, whatever the device can send:
            // a second one would be a different choice, not a wider wire.
            input: Channels::Mono,
            input_rate: settings.sample_rate,
            output,
            output_rate: settings.output_sample_rate,
        }
    }
    /// The rack's ends as its own document asks for them, for a rack whose
    /// caller is a host rather than a device. Nothing here is answered by
    /// hardware: the widths are the two cards' choice ([`crate::Width`]) and the
    /// rates are the ones the caller named, since a host's clock is one clock
    /// both ways. A rack hosted by another rack is hosted by these settings too
    /// — the outer rack hands the frames, which makes it the clock, and the
    /// widths are what the inner rack's cards said when it was saved.
    pub fn of_hosted(settings: &Settings) -> Self {
        let (input, output) = settings.preferences.ends();
        Self {
            input: input.channels(),
            input_rate: settings.sample_rate,
            output: output.channels(),
            output_rate: settings.output_sample_rate.or(settings.sample_rate),
        }
    }
}

/// A card that cannot sit where the rack has put it: the wire that would feed
/// it is another width, and the rack converts at its own two ends, where a
/// stage splits into parallel lanes, and where the rack's own file asks for it
/// by a card wearing a fold ( `Flow::Plugin`'s `fold` ). Anywhere else a wire
/// is a single conductor the operator can see, so the disagreement is refused
/// rather than converted by nobody's decision — the engine has never converted
/// implicitly, and a card dropped into a chain is no reason to start. What the
/// fold does not change is that a conversion is never quiet: it is a node in
/// the graph, a circle on the wire above it, and a word in the file the rack
/// reloads from, so the three refusals this type is the answer to are refusals
/// of *unasked* conversions, which is what they have always been.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidthConflict {
    /// The card that cannot take the wire it is handed.
    pub card: NodeId,
    /// Width of the wire that would feed it.
    pub wire: Channels,
    /// Width the card needs.
    pub wants: Channels,
}

impl WidthConflict {
    /// The disagreement in one line, for whoever is holding the card. `name`
    /// is the card's plugin name when the caller has one.
    pub fn message(&self, name: Option<&str>) -> String {
        format!(
            "{} needs a {} input — the wire feeding it is {}",
            name.unwrap_or("This card"),
            self.wants,
            self.wire
        )
    }
}

/// A width conversion the rack had to make, which the canvas draws as a
/// circle with as many pins as it has channels on each side. Junctions are
/// read back out of a compiled graph rather than recomputed from the cards,
/// so the canvas can never draw a box the engine did not wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Junction {
    /// The conversion node itself.
    pub id: NodeId,
    pub inputs: Channels,
    pub outputs: Channels,
    /// What feeds it, or `None` when it feeds off the rack's `IN` jack.
    pub from: Option<NodeId>,
    /// What it feeds, or `None` when it hands to the rack's `OUT` jack.
    pub to: Option<NodeId>,
}

/// The rack's own `IN` jack and `OUT` jack, as `plan` names them.
const IN: NodeId = NodeId(0);
const OUT: NodeId = NodeId(u64::MAX);

/// Every width conversion in `graph`, in the order the rack is read.
pub fn junctions(graph: &RackGraph) -> Vec<Junction> {
    let mut found = graph
        .nodes
        .iter()
        .filter_map(|(id, kind)| match *kind {
            NodeKind::ChannelMap { inputs, outputs } => Some(Junction {
                id: *id,
                inputs,
                outputs,
                from: graph
                    .connections
                    .iter()
                    .find(|edge| edge.to == *id)
                    .map(|edge| edge.from)
                    .filter(|from| *from != IN),
                to: graph
                    .connections
                    .iter()
                    .find(|edge| edge.from == *id)
                    .map(|edge| edge.to)
                    .filter(|to| *to != OUT),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|junction| {
        graph
            .priority
            .get(&junction.id)
            .copied()
            .unwrap_or_default()
    });
    found
}

/// The key under which the engine registers one wire's meter, trim and switch,
/// shared by every place the rack talks to its own wire table — the setters, the
/// build, and the canvas. A card owns two slots, one per side, next to each
/// other; the capture node's output side (id `0`, the IN jack) and the rack's
/// output jack — the master slot — are the two keys no card can hold, because
/// the card ids the rack hands out stop far below the engine's bound.
pub(crate) fn wire_slot_key(id: u64, side: bool) -> Option<u64> {
    if id == MASTER_WIRE_KEY {
        Some(MASTER_WIRE_KEY)
    } else {
        card_wire_key(id, side)
    }
}
/// The gain a trim of `db` decodes to. One spelling of the dB law, because the
/// white line on a meter, the number a preset saves and the gain the engine
/// applies have to be the same three views of one number.
pub(crate) fn linear_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A saved picture read through a loader: the cards it names, instantiated, and the
/// byte-state each of them is to come back in.
pub struct Roster {
    pub cards: Vec<Card>,
    pub states: BTreeMap<NodeId, Vec<u8>>,
}
/// Build the cards and byte-states a saved picture names, through `load` — the
/// same loader every file drop and every session start uses, with the same
/// refusals: ids that collide, a plugin that no longer carries the width its wire
/// was cut for, a routing expression that contradicts the roster. A settings file,
/// a preset slot, a host's state blob and an outer rack's card hold the same kind
/// of record, so the same rules read them; only the voice of the refusal belongs
/// to the caller, because a preset is being asked for by name and a session start
/// is not.
///
/// The loader is a parameter rather than a field because *which* files may be
/// opened is whoever holds the rack's business — a window opens what the operator
/// drops on it, a host opens what its own sandbox permits — while what a saved
/// roster means, and what refuses to come back, is the rack's.
pub fn roster(
    picture: &crate::RackPreferences,
    load: &mut dyn FnMut(&Path) -> Result<Entry, String>,
) -> Result<Roster, String> {
    let mut cards: Vec<Card> = Vec::new();
    let mut states = BTreeMap::new();
    for saved in &picture.plugins {
        if saved.id == 0
            || saved.id > 1_000_000
            || cards.iter().any(|card: &Card| card.id.0 == saved.id)
        {
            return Err("Invalid or duplicate saved plugin instance ID".into());
        }
        let entry = load(&saved.path)
            .map_err(|e| format!("Could not restore '{}': {e}", saved.path.display()))?;
        let mut card = Card::new(
            NodeId(saved.id),
            saved.path.clone(),
            entry,
            saved.class.clone(),
            saved.name.clone(),
            saved.width.and_then(Channels::new),
        )
        .map_err(|e| format!("Could not restore '{}': {e}", saved.path.display()))?;
        // The width the chain was built around is a fact about this rack, and a
        // card that cannot come back at its saved width stops the load in words.
        if let Some(width) = saved.width
            && card.inputs.count() != width as usize
        {
            return Err(format!(
                "Could not restore '{}': {} no longer carries {width} channels on its main input",
                saved.path.display(),
                card.name,
            ));
        }
        card.stage = saved.stage;
        card.branch = saved.branch;
        card.span = saved.span;
        cards.push(card);
        if let Some(bytes) = &saved.state {
            states.insert(NodeId(saved.id), bytes.clone());
        }
    }
    if let Some(root) = picture
        .plugins
        .iter()
        .find_map(|saved| saved.routing.clone())
    {
        root.validate().map_err(|e| e.to_string())?;
        let expected = cards.iter().map(|card| card.id.0).collect::<BTreeSet<_>>();
        if root.ids().into_iter().collect::<BTreeSet<_>>() != expected {
            return Err("Saved routing does not match the plugin roster".into());
        }
        cards = arrange_flow(cards, root).map_err(|e| e.to_string())?;
    }
    // The same one-time import of an unambiguous legacy layout that the start of
    // a session performs: a loaded rack must arrive wearing what it will keep,
    // not acquire it on its first edit.
    if cards.iter().all(|card| card.routing.is_none())
        && let Ok(root) = flow(&cards)
    {
        let root = Arc::new(root);
        for card in &mut cards {
            card.routing = Some(root.clone());
        }
    }
    Ok(Roster { cards, states })
}

/// A card's own name, for the lines an operator is told about it.
fn name(cards: &[Card], id: NodeId) -> Option<&str> {
    cards
        .iter()
        .find(|card| card.id == id)
        .map(|card| card.name.as_str())
}
/// The rack's own number for a jack, read back as a width: `0` for one channel
/// and `1` for two, which is how a hosted rack says its `IN` and `OUT` rows
/// ([`crate::PUBLISHED_IN_WIDTH`]) and how an outer rack hears them. A number
/// that is neither — or not a number at all — is not a jack, and a rack does not
/// guess a width out of an answer it does not have.
fn published(said: f64) -> Option<Channels> {
    if !said.is_finite() {
        return None;
    }
    Some(if said < 0.5 {
        Channels::Mono
    } else {
        Channels::Stereo
    })
}
/// Turn a refused arrangement into the line the rack answers with. The card
/// that cannot take its wire is named, so a refused drop says which card it
/// was rather than reporting an anonymous routing failure. The drop asks the
/// same question the apply does, so a card is answered at the drop exactly
/// when it would be refused by the graph — no sooner, and no later.
pub(crate) fn refuse(
    built: Result<(RackGraph, BTreeMap<NodeId, Binding>), WidthConflict>,
    cards: &[Card],
) -> Result<(RackGraph, BTreeMap<NodeId, Binding>), String> {
    built.map_err(|conflict| conflict.message(name(cards, conflict.card)))
}
/// Ask the plan to wire an arrangement, and fold the wire wherever the
/// arrangement cannot be wired without it.
///
/// The question is the one the drop has always asked — the same `chain` the
/// apply asks — and the first answer is the plain one: an arrangement whose
/// cards already match the wires reaching them is seated exactly as offered and
/// nothing is said. A disagreement is where this differs from a refusal. The
/// plan names the card that cannot take its wire, so the rack asks again with
/// that card wearing a fold, which is the document's way of saying *this card
/// drinks the wire folded to its own width*; and it asks again after that,
/// because a card dropped between two others can put two wires out of
/// agreement at once (Nice Gate out stereo into Nice Echo, whose mono tail then
/// reaches a second gate that wants stereo). Each pass either satisfies the
/// plan or adds a fold the plan itself asked for, so the loop ends with the
/// arrangement wired or with a refusal, and never with a card in the rack that
/// has nothing to hook to it.
///
/// That is the whole of it: the fold is decided by the widths, not by a guess
/// about what the operator meant, and it is written in the same routing document
/// that says which card follows which. An arrangement that still cannot be wired
/// after a fold is refused in the engine's own words about the card that gave
/// out, exactly as it was before — the fold earns its place by being asked for,
/// which is why a rack whose cards already fit never grows one.
///
/// Returns the cards to seat, which are the ones handed in unless a fold had to
/// be written, and the cards that came to wear one, in the order the plan asked.
pub(crate) fn seat(
    cards: Vec<Card>,
    route: Route,
) -> Result<(Vec<Card>, Vec<WidthConflict>), String> {
    let mut cards = cards;
    let mut folded = Vec::new();
    loop {
        match chain(&cards, route) {
            Ok(_) => return Ok((cards, folded)),
            Err(conflict) => {
                // The wish is a word in the expression, so a rack whose
                // expression cannot be read — a legacy file whose lane spans
                // cross — is answered with the disagreement the plan named,
                // which the operator can act on, rather than with a projection
                // failure they never asked about.
                let Ok(mut root) = flow(&cards) else {
                    return Err(conflict.message(name(&cards, conflict.card)));
                };
                // A card the plan has just refused is in the arrangement, so a
                // fold landing on nothing means the arrangement this has is not
                // the arrangement the plan saw — a bug rather than a gesture to
                // answer. And a card already wearing a fold is the plan refusing
                // the same card twice, which no width arithmetic does: both are
                // answered with the refusal the operator would have got before
                // the fold existed.
                if !root.set_fold(conflict.card.0, true) || folded.contains(&conflict) {
                    return Err(conflict.message(name(&cards, conflict.card)));
                }
                folded.push(conflict);
                cards = arrange_flow(cards, root)?;
            }
        }
    }
}
/// The line that says a card was seated by way of a fold: the same card, the
/// same two widths and the same order as the refusal sentence, because what the
/// operator is being told is the same fact with a different ending.
pub(crate) fn folded(cards: &[Card], folds: &[WidthConflict]) -> String {
    let said = |id: NodeId| name(cards, id).unwrap_or("This card");
    match folds {
        [] => String::new(),
        [one] => format!(
            "{} takes a {} input — the rack folds the {} wire feeding it",
            said(one.card),
            one.wants,
            one.wire
        ),
        many => {
            // More than one at a time means a card was dropped in the middle of a
            // chain of cards that disagree all the way along. The line names the
            // cards it can and says how many more there are, rather than the
            // operator counting circles to work out what the rack did.
            let names = many
                .iter()
                .map(|fold| said(fold.card))
                .take(3)
                .collect::<Vec<_>>();
            let extra = many.len() - names.len();
            let who = if extra == 0 {
                names.join(", ")
            } else {
                format!("{} and {extra} more", names.join(", "))
            };
            format!("{who} fold the wires feeding them")
        }
    }
}

pub fn chain(
    cards: &[Card],
    route: Route,
) -> Result<(RackGraph, BTreeMap<NodeId, Binding>), WidthConflict> {
    if cards.iter().any(|card| card.routing.is_some()) {
        let root = flow(cards).expect("validated routing and roster");
        let shapes = cards
            .iter()
            .map(|card| (card.id.0, (card.inputs, card.outputs)))
            .collect();
        let graph = plan_flow(&root, &shapes, route)?;
        return Ok((
            graph,
            cards
                .iter()
                .map(|card| (card.id, card.binding.clone()))
                .collect(),
        ));
    }
    let mut bindings = BTreeMap::new();
    let stages = branches(cards)
        .into_iter()
        .map(|stage| {
            stage
                .into_iter()
                .map(|lane| crate::layout::Lane {
                    start: lane.start,
                    end: lane.end,
                    chain: lane
                        .cards
                        .into_iter()
                        .map(|card| {
                            bindings.insert(card.id, card.binding.clone());
                            (card.id, card.inputs, card.outputs)
                        })
                        .collect(),
                })
                .collect()
        })
        .collect::<Vec<StagePlan>>();
    plan(&stages, route).map(|graph| (graph, bindings))
}
/// The wiring itself, carried out on card shapes — id, input count, output
/// count — rather than on loaded plugins, so the width arithmetic can be
/// witnessed without a single CLAP file on disk. The shapes arrive grouped
/// the way `branches` groups cards: stages left to right, each stage a set of
/// lanes with their own column spans, top lane down, each lane a serial chain.
///
/// A stage is read column by column. A wire enters the stage's left boundary;
/// at each interior boundary, the wires that *arrive* there — the tails of
/// lanes ending at it, the chain wires of cards seated inside it, and the one
/// wire still running straight through — are resolved: one arrival passes
/// through and stays the live wire, two or more join at a `Mixer` born at that
/// boundary, and a lane head seating on the boundary drinks the live wire
/// instead (the trunk forking to heads needs no node: it is a split, drawn as
/// a ring). Cards only convert widths where a split lets them: the rack's own
/// `IN` jack and a boundary where more than one lane head seats.
#[derive(Clone)]
enum Feed {
    /// A wire already built, carried by node and width.
    Wired(NodeId, Channels),
    /// The tail wire of a lane: its last card's output, running to the
    /// lane's end boundary.
    Tail(usize),
    /// The chain wire entering a card seated inside a boundary: the output
    /// of the card one step before it in its lane.
    Mid(usize, usize),
    /// The mixer born at a boundary, fed by that boundary's arrivals.
    Mixer(usize),
}
/// What arrives at one column boundary of a stage, as seen before any node
/// is born: the live wire heads seat on, the mixer (with its feeds, top lane
/// down) if two or more arrivals join, the count of lane heads seating here,
/// and whether this is the stage's own left edge.
struct Boundary {
    signal: Feed,
    mixer: Option<Vec<Feed>>,
    starts: usize,
    first: bool,
}
/// Sweep a stage's columns left to right, purely — no nodes, no birthing —
/// to work out what each boundary carries. `entry` is the wire entering the
/// stage's left edge.
fn boundaries(stage: &StagePlan, entry: Feed) -> Vec<Boundary> {
    let width = stage.iter().map(|lane| lane.end).max().unwrap_or(0);
    let mut live = Some(entry.clone());
    let mut sweep = Vec::with_capacity(width + 1);
    for column in 0..=width {
        let ends: Vec<usize> = (0..stage.len())
            .filter(|&lane| stage[lane].end == column)
            .collect();
        let starts = stage.iter().filter(|lane| lane.start == column).count();
        let mids: Vec<(usize, usize)> = (0..stage.len())
            .filter_map(|lane| {
                column
                    .checked_sub(stage[lane].start)
                    .filter(|&at| at > 0 && at < stage[lane].chain.len())
                    .map(|at| (lane, at))
            })
            .collect();
        let (signal, mixer) = if ends.is_empty() {
            let signal = live.clone().unwrap_or_else(|| entry.clone());
            if starts > 0 {
                live = None;
            }
            (signal, None)
        } else {
            let mut feeds: Vec<Feed> = ends.iter().map(|&lane| Feed::Tail(lane)).collect();
            feeds.extend(mids.iter().map(|&(lane, at)| Feed::Mid(lane, at - 1)));
            feeds.extend(live.take());
            if feeds.len() == 1 {
                let wire = feeds.into_iter().next().unwrap();
                live = (starts == 0 && mids.is_empty()).then(|| wire.clone());
                (wire, None)
            } else {
                live = None;
                (Feed::Mixer(column), Some(feeds))
            }
        };
        sweep.push(Boundary {
            signal,
            mixer,
            starts,
            first: column == 0,
        });
    }
    sweep
}
/// The graph under construction with its two counters: `born` ranks nodes in
/// reading order — the plan the DSP runs — and `next_id` hands out auxiliary
/// ids (maps and mixers) descending from just under `OUT`, exactly as before
/// lanes gave each lane its own span.
struct Wiring {
    graph: RackGraph,
    born: u64,
    next_id: u64,
}
impl Wiring {
    fn next(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id -= 1;
        id
    }
    fn bear(&mut self) -> u64 {
        let rank = self.born;
        self.born += 1;
        rank
    }
    fn map(&mut self, from: NodeId, inputs: Channels, outputs: Channels) -> NodeId {
        let map = self.next();
        let rank = self.bear();
        self.graph.priority.insert(map, rank);
        self.graph
            .nodes
            .insert(map, NodeKind::ChannelMap { inputs, outputs });
        self.graph.connections.push(Connection { from, to: map });
        map
    }
    fn card(&mut self, from: NodeId, id: NodeId, inputs: Channels, outputs: Channels) {
        let rank = self.bear();
        self.graph.priority.insert(id, rank);
        self.graph
            .nodes
            .insert(id, NodeKind::Plugin { inputs, outputs });
        self.graph.connections.push(Connection { from, to: id });
    }
    /// A mixer and its risers, feeds top lane down: every feed is raised to
    /// the join width — riser born before the mixer, so the plan still reads
    /// top-down — and then the mixer node itself is born.
    fn mixer(&mut self, feeds: Vec<(NodeId, Channels)>) -> (NodeId, Channels) {
        let join = feeds
            .iter()
            .map(|(_, width)| *width)
            .max()
            .unwrap_or(Channels::Mono);
        let mut raised = Vec::with_capacity(feeds.len());
        for (node, width) in feeds {
            raised.push(if width == join {
                node
            } else {
                self.map(node, width, join)
            });
        }
        let id = self.next();
        let rank = self.bear();
        self.graph.priority.insert(id, rank);
        self.graph.nodes.insert(id, NodeKind::Mixer(join));
        for riser in raised {
            self.graph.connections.push(Connection {
                from: riser,
                to: id,
            });
        }
        (id, join)
    }
}
/// What has been born inside one stage so far: each lane's card outputs, and
/// the mixers at boundaries already raised. A mixer is memoised so the card
/// that consumes it is born after it, whenever that consumption is reached.
#[derive(Default)]
struct StageWiring {
    cards: Vec<Vec<(NodeId, Channels)>>,
    mixers: BTreeMap<usize, (NodeId, Channels)>,
}
/// Resolve a boundary feed to the wire (node, width) it stands for, birthing
/// whatever it depends on first: a lane up to its tail (or up to a seated
/// card), and mixers recursively. Feeds always descend in column, so the
/// recursion terminates.
fn feed_wire(
    wiring: &mut Wiring,
    stage: &StagePlan,
    sweep: &[Boundary],
    lanes: &mut StageWiring,
    index: usize,
    feed: Feed,
) -> Result<(NodeId, Channels), WidthConflict> {
    match feed {
        Feed::Wired(node, width) => Ok((node, width)),
        Feed::Tail(lane) => {
            birth_lane(wiring, stage, sweep, lanes, index, lane, None)?;
            Ok(lanes.cards[lane][stage[lane].chain.len() - 1])
        }
        Feed::Mid(lane, at) => {
            birth_lane(wiring, stage, sweep, lanes, index, lane, Some(at))?;
            Ok(lanes.cards[lane][at])
        }
        Feed::Mixer(column) => {
            if let Some(wire) = lanes.mixers.get(&column) {
                return Ok(*wire);
            }
            let feeds = sweep[column].mixer.clone().unwrap_or_default();
            let mut raised = Vec::with_capacity(feeds.len());
            for feed in feeds {
                raised.push(feed_wire(wiring, stage, sweep, lanes, index, feed)?);
            }
            let wire = wiring.mixer(raised);
            lanes.mixers.insert(column, wire);
            Ok(wire)
        }
    }
}
/// Birth a lane's cards, chain head to tail, up to the whole lane or up to
/// (and including) one seated card. A head seats on its boundary's live
/// wire; a card seated at a boundary where a mixer joins is fed by that
/// mixer; anywhere else the chain carries the wire. Widths convert only at
/// a head seating on a split.
fn birth_lane(
    wiring: &mut Wiring,
    stage: &StagePlan,
    sweep: &[Boundary],
    lanes: &mut StageWiring,
    index: usize,
    lane: usize,
    upto: Option<usize>,
) -> Result<(), WidthConflict> {
    let target = upto.map_or(stage[lane].chain.len(), |at| {
        (at + 1).min(stage[lane].chain.len())
    });
    while lanes.cards[lane].len() < target {
        let at = lanes.cards[lane].len();
        let (id, inputs, outputs) = stage[lane].chain[at];
        let column = stage[lane].start + at;
        let (node, width) = if at == 0 {
            feed_wire(
                wiring,
                stage,
                sweep,
                lanes,
                index,
                sweep[column].signal.clone(),
            )?
        } else if sweep[column].mixer.is_some() {
            feed_wire(wiring, stage, sweep, lanes, index, Feed::Mixer(column))?
        } else {
            lanes.cards[lane][at - 1]
        };
        if inputs != width {
            let converts =
                at == 0 && ((sweep[column].first && index == 0) || sweep[column].starts > 1);
            if !converts {
                return Err(WidthConflict {
                    card: id,
                    wire: width,
                    wants: inputs,
                });
            }
            let map = wiring.map(node, width, inputs);
            wiring.card(map, id, inputs, outputs);
        } else {
            wiring.card(node, id, inputs, outputs);
        }
        lanes.cards[lane].push((id, outputs));
    }
    Ok(())
}
fn plan(stages: &[StagePlan], route: Route) -> Result<RackGraph, WidthConflict> {
    let mut wiring = Wiring {
        graph: RackGraph::default(),
        born: 0,
        next_id: u64::MAX - 1,
    };
    let input = IN;
    let output = OUT;
    // `branches` hands out the cards the way the rack is read: stage by
    // stage, top lane down, chain head to tail. Ranking every node at its
    // creation step is therefore the layout's reading order, and
    // `RackGraph::priority` makes the compile plan run lanes top-down — the
    // bottom lane starts its block work where the lane above ended.
    wiring
        .graph
        .nodes
        .insert(input, NodeKind::Input(route.input));
    let rank = wiring.bear();
    wiring.graph.priority.insert(input, rank);
    wiring
        .graph
        .nodes
        .insert(output, NodeKind::Output(route.output));
    let mut previous = input;
    let mut trunk = route.input;
    for (index, stage) in stages.iter().enumerate() {
        let sweep = boundaries(stage, Feed::Wired(previous, trunk));
        let width = stage.iter().map(|lane| lane.end).max().unwrap_or(0);
        let mut lanes = StageWiring {
            cards: vec![Vec::new(); stage.len()],
            ..StageWiring::default()
        };
        for lane in 0..stage.len() {
            birth_lane(&mut wiring, stage, &sweep, &mut lanes, index, lane, None)?;
        }
        // Mixers nothing consumed inside a lane still close the stage: a
        // legacy stage's end-boundary mixer lands here, after every lane's
        // cards, exactly as the old per-stage join did.
        for column in 0..=width {
            if sweep[column].mixer.is_some() {
                feed_wire(
                    &mut wiring,
                    stage,
                    &sweep,
                    &mut lanes,
                    index,
                    Feed::Mixer(column),
                )?;
            }
        }
        let (node, carried) = feed_wire(
            &mut wiring,
            stage,
            &sweep,
            &mut lanes,
            index,
            sweep[width].signal.clone(),
        )?;
        previous = node;
        trunk = carried;
    }
    if trunk != route.output {
        previous = wiring.map(previous, trunk, route.output);
    }
    wiring.graph.connections.push(Connection {
        from: previous,
        to: output,
    });
    // The output was in the graph from the start but is ranked last: the
    // master trim and metering belong after the last card, as they do on the
    // DSP timeline.
    let rank = wiring.bear();
    wiring.graph.priority.insert(output, rank);
    Ok(wiring.graph)
}
/// Lower the same structured expression edited by drag/drop. Branches are
/// born top-to-bottom; mixers are local to their Parallel expression.
fn plan_flow(
    root: &crate::layout::Flow,
    shapes: &BTreeMap<u64, (Channels, Channels)>,
    route: Route,
) -> Result<RackGraph, WidthConflict> {
    fn lower(
        w: &mut Wiring,
        root: &crate::layout::Flow,
        shapes: &BTreeMap<u64, (Channels, Channels)>,
        feed: (NodeId, Channels),
        convert: bool,
    ) -> Result<(NodeId, Channels), WidthConflict> {
        use crate::layout::Flow;
        match root {
            Flow::Empty => Ok(feed),
            Flow::Plugin { id, fold } => {
                let (inputs, outputs) = shapes[id];
                let mut node = feed.0;
                if inputs != feed.1 {
                    // Two ways a card comes to be fed a wire of another width, and
                    // they are not the same act. `convert` is a *place* the rack
                    // folds at — its own jack, or the head of a branch — where the
                    // fold belongs to the arrangement rather than to anybody's wish.
                    // `fold` is a card's own, written into its document by the
                    // operator who seated it there knowing the wire was another
                    // width: Nice Gate out stereo into Nice Echo. Either earns a
                    // `ChannelMap` node, and so a circle on the wire; neither is
                    // implicit, which is what this law has always been about. A card
                    // wearing no wish and standing mid-chain is refused here exactly
                    // as it was before this line grew.
                    if !convert && !*fold {
                        return Err(WidthConflict {
                            card: NodeId(*id),
                            wire: feed.1,
                            wants: inputs,
                        });
                    }
                    node = w.map(node, feed.1, inputs);
                }
                w.card(node, NodeId(*id), inputs, outputs);
                Ok((NodeId(*id), outputs))
            }
            Flow::Series(children) => {
                let mut value = feed;
                for (i, child) in children.iter().enumerate() {
                    value = lower(w, child, shapes, value, convert && i == 0)?;
                }
                Ok(value)
            }
            Flow::Parallel(children) => {
                let feeds = children
                    .iter()
                    .map(|child| lower(w, child, shapes, feed, true))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(w.mixer(feeds))
            }
        }
    }
    let mut w = Wiring {
        graph: RackGraph::default(),
        born: 0,
        next_id: u64::MAX - 1,
    };
    let input = NodeId(0);
    let output = NodeId(u64::MAX);
    w.graph.nodes.insert(input, NodeKind::Input(route.input));
    let rank = w.bear();
    w.graph.priority.insert(input, rank);
    let (mut tail, width) = lower(&mut w, root, shapes, (input, route.input), true)?;
    if width != route.output {
        tail = w.map(tail, width, route.output);
    }
    w.graph.nodes.insert(output, NodeKind::Output(route.output));
    w.graph.connections.push(Connection {
        from: tail,
        to: output,
    });
    let rank = w.bear();
    w.graph.priority.insert(output, rank);
    Ok(w.graph)
}
/// Master metering, published as f32 bits by the DSP thread and read by the
/// window. `input`/`output` carry linear RMS; the peak fields carry linear
/// *true* peak (dBTP), reconstructed between the samples, so a reading above
/// `1.0` means the signal would clip a converter downstream.
#[derive(Default)]
pub struct Levels {
    pub input: AtomicU32,
    pub output: AtomicU32,
    pub input_peak: AtomicU32,
    pub output_peak: AtomicU32,
    pub updated: AtomicU64,
}
struct Action {
    settings: Settings,
    cards: Vec<Card>,
    reply: Option<Sender<Result<(), String>>>,
    rollback: bool,
}
/// Which transport the device thread brought back: the two rings for a
/// worker to own, or the slot the rack's own chain gets installed into.
/// Everything downstream of an open — reuse across a roster edit, the
/// rollback when building fails, the retirement when the rack closes —
/// carries this instead of guessing which road the transport took.
enum Line {
    Rings(Endpoints),
    Graph(GraphHandle),
}
/// Who hands the rack its blocks.
///
/// A device does, on a thread the rack owns or inside the driver's own
/// callback: that is [`Clock::Device`], and it is every rack that has ever
/// opened a transport. [`Clock::Hosted`] is the rack as a plugin inside a host —
/// including inside another rack, which is only a host with a canvas. The host's
/// `process` is called once per block by somebody who has already promised the
/// driver's rules of their own caller, so the chain needs no stream and no clock
/// of its own, only the slot it rests in between calls
/// ([`GraphHandle::borrowed`]).
///
/// What differs is not the chain but who is answerable for it, and that shows up
/// in two places: whether silence from the caller means the chain died (a driver
/// that stopped delivering does, a host whose transport is stopped does not), and
/// whether asking for devices makes any sense at all (it does not, and so a
/// hosted rack's open answers on the spot, from no thread).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clock {
    Device,
    Hosted,
}
/// What the open step answers with: the line the chain is to run on, and what
/// the rack has to keep alongside it.
///
/// A device answers with the streams it opened and the settings those streams
/// resolved to — the settings the next roster edit is judged against when the
/// rack asks whether the transport may be reused. A rack whose backend is off
/// answers with `Silent`, and that is still a chain: the plugins are built so
/// they go on answering controls and editors with no transport under them.
/// A rack whose caller is a host answers with a borrowed slot: the line is
/// already there, because the caller's callback is the line.
#[allow(clippy::large_enum_variant)] // the device's answer carries a driver by value, the way
// `DeviceStreams` is handed about everywhere else; the channel it travels through boxes the
// payload regardless, and an open happens once per edit rather than once per block.
enum Opened {
    Device {
        io: DeviceStreams,
        line: Line,
        settings: Settings,
    },
    Borrowed {
        handle: GraphHandle,
        settings: Settings,
    },
    Silent,
}
type OpenResult = Result<Opened, String>;
struct Opening {
    result: Receiver<OpenResult>,
    action: Action,
    /// When the thread asking for devices started. A driver that never answers
    /// would otherwise hold `busy()` — and with it every interaction the window
    /// offers, the drop queue first — for the rest of the session.
    since: Instant,
}
/// How long the rack waits for a thread that is opening devices before it says
/// so and lets the window be used again. A driver is entitled to take a moment
/// with a device it has never seen; it is not entitled to hold the application.
const OPENING_LIMIT: Duration = Duration::from_secs(20);
/// Streams nobody is waiting for any more. Devices opened after the rack
/// stopped waiting must not be dropped by the thread that opened them, because
/// releasing a driver from a thread nobody is watching is the fault the
/// deadline exists to stay out of, so they are kept mapped here instead.
static ABANDONED: Mutex<Vec<DeviceStreams>> = Mutex::new(Vec::new());
/// Whether two settings would drive the same streams. Everything counts but the
/// saved plugin list and the window, because neither of those is a device: a
/// different chain in the same window on the same interface is not a reason to
/// stop a driver and start it again.
fn same_devices(one: &Settings, other: &Settings) -> bool {
    one.backend == other.backend
        && one.input_device == other.input_device
        && one.output_device == other.output_device
        && one.jack_output_right == other.jack_output_right
        && one.output_channels == other.output_channels
        // A second output pair is a channel list the driver was opened with, so
        // adding or removing one is a different set of streams, not the same one
        // carrying a new line in a file. And a pair riding another driver is a
        // second driver loaded beside the first, which no reuse can arrange.
        && one.asio_second_output == other.asio_second_output
        && one.asio_second_device == other.asio_second_device
        && one.sample_rate == other.sample_rate
        && one.output_sample_rate == other.output_sample_rate
        && one.period_size == other.period_size
        && one.output_period_size == other.output_period_size
        && one.input_latency == other.input_latency
        && one.output_cushion == other.output_cushion
        && one.input_channel == other.input_channel
}
/// Where a rack's picture goes when it is being held by somebody else.
///
/// The one shape is the one the file gets: [`crate::RackPreferences`], the whole
/// document, because a partial picture is how a saved rack comes back missing a cable.
pub(crate) type Document = std::sync::Arc<dyn Fn(&crate::RackPreferences) + Send + Sync>;
pub struct Runtime {
    pub cards: Vec<Card>,
    pub applied: Settings,
    pub message: String,
    pub levels: Arc<Levels>,
    /// Per-wire meter table shared with the DSP thread. Each wire of a
    /// metered plugin takes a slot when its chain is handed to the audio
    /// side, keyed `id << 1 | side`, and the GUI samples by the same key.
    /// The capacity is fixed at startup so a wider plan leaves its extra
    /// wires unmeasured instead of making the audio side allocate.
    pub wires: Arc<crate::routing::audio::WireLevels>,
    pub timings: Arc<crate::routing::audio::ProcessingTimes>,
    /// The surgical lens. One ward, attached to every chain built the way
    /// the wire table is, and aimed by a click: `Ward` keeps its own
    /// status atomics, so nothing else here carries the mode's state.
    pub surg: Arc<crate::surg::Ward>,
    /// The sample rate the running chain was built at — the clock a ward
    /// must close its periods under. Zero: no chain has been built yet.
    pub live_rate: f64,
    pub(crate) session: Option<LiveSession>,
    /// The session the chain before this one was built from, held between the
    /// moment it came off the transport and the moment the next chain is ready.
    /// Its instances are off the transport but they are still the plugins the
    /// cards name, so the ones a roster edit did not touch go forward into the
    /// new chain (`LiveSession::reusing`) instead of being saved, thrown away and
    /// rebuilt from their own state — which is also what their editor windows are
    /// attached to.
    retired: Option<LiveSession>,
    pub(crate) editor_geometry: BTreeMap<NodeId, crate::EditorGeometry>,
    persistence: crate::persistence::Persistence,
    pub(crate) persistence_path: Option<PathBuf>,
    /// Where the rack's picture goes when its holder is keeping it: a host's state
    /// blob, or nothing.
    ///
    /// A rack that owns its record writes `persistence_path` and leaves this `None`.
    /// A rack standing in a host has no record — see [`Runtime::hosted`] — so without
    /// a door here, an operator's edit on the rack's panel inside a DAW would live
    /// only in that rack and be gone when the session was saved. This is the door the
    /// same moment goes out of either way: see [`Runtime::persist_document`].
    ///
    /// `Send + Sync` because the sink belongs to whoever made the rack — a plugin's
    /// own parameter mirror — and not to the thread this rack's cards live on. It is
    /// called from this thread only, which is the one [`crate::body::Main`] admits.
    pub(crate) host: Option<Document>,
    /// The gain staging the rack remembers: every wire's trim in dB, keyed
    /// `(card id, is output)`. The GUI holds the copy the operator drags and
    /// types; this is the copy the rack keeps, written by [`Runtime::set_trim`]
    /// and read back when a wire's meter is born, so a resumed rack starts at
    /// the levels it was left at. Card ids are never reused — `next_id` only
    /// ever grows, past every id a file named — so a remembered trim cannot
    /// drift onto a different card. What is *not* in here is clip state, for
    /// the reason [`crate::SavedPlugin`] spells out: a held clip is a report
    /// about audio that already passed.
    trims: BTreeMap<(u64, bool), f32>,
    /// The breaks the rack remembers: one entry per wire the operator left
    /// open, keyed `(card id, is output)` exactly as [`Runtime::trims`] is. A
    /// set rather than a map, because a break has no magnitude to carry — a
    /// cable is broken or it is not, and "how broken" is a question only a
    /// trim answers. The GUI asks for it the way it asks for a trim, on a
    /// wire's meter making its way out to the canvas, so a resumed rack starts
    /// with the switches as they were left. Card ids are never reused, so a
    /// remembered break cannot drift onto a different card.
    open_circuits: BTreeSet<(u64, bool)>,
    /// The wire meters the operator left inverted, keyed exactly as
    /// [`Runtime::open_circuits`] is. A polarity is an operation the meter
    /// performs on its terminal — the sign of the trim's own multiplier —
    /// and like the trim and the switch it is a decision about how the rack
    /// runs, so the rack remembers it, saves it, and re-states it onto
    /// every chain.
    inversions: BTreeSet<(u64, bool)>,
    /// The wire meters the operator left running hot, keyed exactly as
    /// [`Runtime::inversions`] is. A hot meter is a reading decision, not an
    /// operation on the signal: the meter keeps its column, reads to the
    /// rack's own overshoot budget and turns red only above it, because an operator driving a modeled box past its knees chose that
    /// drive, and the trim beside the meter is where it was written down.
    /// The rack remembers it like it remembers the trims and the switches —
    /// a resumed rack whose meters went plain again would report deliberate
    /// drive as errors nobody committed.
    hot_meters: BTreeSet<(u64, bool)>,
    bypassed: BTreeSet<u64>,
    paused: BTreeSet<u64>,
    /// The level a wire's minimised meter has to reach to light up, in dBFS —
    /// the rack's one view preference, held next to the trims because it is
    /// remembered the same way: the GUI reads and writes this copy every frame
    /// and [`Runtime::persist_document`] is the only thing that puts it in a file.
    meter_gate_db: f32,
    /// The preset the rack last wore, by name — see [`crate::RackPreferences`].
    /// The GUI writes it at a save and at a load, and at nothing else;
    /// [`Runtime::document_preferences`] carries it into every file, so the
    /// name a player saved under is the name the next opening reads back.
    pub(crate) preset_name: Option<String>,
    /// The byte-states of a load the rack has begun, waiting for the moment
    /// the build site takes them.
    ///
    /// They wait rather than going into `states` at once because of what a
    /// roster edit does on its way down: the chain being stopped is asked
    /// what its plugins hold *now*, and that answer is extended into
    /// `states`. A preset written into the map before that capture would be
    /// overwritten by the live rack it is replacing — the load would apply
    /// the picture the player was leaving, which is the whole thing a load
    /// must not do. Held aside, they are the last word instead of the first:
    /// the build takes these bytes and no others, and the instances the
    /// stopped chain offers for reuse are refused for this one build, because
    /// a load is a load and the plugins it names come back as the file saved
    /// them, not as the live rack left them.
    preset_states: Option<BTreeMap<NodeId, Vec<u8>>>,
    /// The name a begun load will leave on the title bar, kept until the
    /// chain it asked for actually arrives: a load the audio refuses is a
    /// load that did not happen, and the rack keeps the name it wore before
    /// it was attempted. `None` outer is no load waiting; `Some(None)` is
    /// the load list's `Default` row, which names itself by the module's
    /// word and not by a slot.
    pending_preset: Option<Option<String>>,
    /// The byte-states a begun load replaced, kept for the same reason: if
    /// the chain refuses to come up and the rack goes back to the roster it
    /// had, it goes back to what those plugins were holding too, rather than
    /// to the preset's bytes half-applied to a roster that never arrived.
    pre_load_states: Option<BTreeMap<NodeId, Vec<u8>>>,
    worker: Option<JoinHandle<Endpoints>>,
    /// Who hands this rack its blocks, and so what its silence means. Fixed for
    /// the life of the rack: a rack does not change from being its own process
    /// to being somebody's plugin, and the two answers to "where do the frames
    /// come from" are asked before the first chain is ever built.
    clock: Clock,
    stopping: Option<JoinHandle<()>>,
    io: Option<DeviceStreams>,
    /// The rings of `io` while no worker owns them. `spawn_dsp` returns them
    /// when its owner stops, so an edit that only changes the chain can hand
    /// them to the next one and leave the streams — and the driver behind them
    /// — exactly as they are.
    idle: Option<Endpoints>,
    /// The transport's chain slot, for a graphed transport: the devices own
    /// the callback, the rack owns this handle, and [`GraphHandle::install`]
    /// and [`GraphHandle::reclaim`] are how a chain gets onto the driver's
    /// thread and off it without the driver ever being stopped. `None` says
    /// these streams are a worker-path pair, and `worker`/`idle` above own
    /// everything worth owning.
    graph: Option<GraphHandle>,
    /// The door a caller brought for this rack to stand at, for as long as that
    /// caller exists. [`Runtime::hosted_on`] is the only way to have one.
    ///
    /// A rack that opens its own transport makes a fresh slot for every open and
    /// lets it go with the open, which is right when the rack is the one deciding
    /// when to open: the door belongs to the arrangement behind it. A rack inside a
    /// plugin has no such say — its caller's `process` has already been handed a
    /// clone of the door, on the host's audio thread, before the first chain was
    /// ever built, and that clone cannot be taken back between blocks. So the door
    /// outlives every chain, and what comes and goes is what stands behind it:
    /// the `graph` field above still says whether the rack currently owes a
    /// chain, and an empty door answers a drive as silence, which is what a rack
    /// between chains has always sounded like.
    line: Option<GraphHandle>,
    /// Whether a chain is on that slot. The graphed answer to "a worker
    /// owns the rings": a roster edit waits for the chain to come down —
    /// the same request, the same acknowledgement, only the callback gives
    /// it between blocks instead of a thread between polls.
    graph_running: bool,
    /// The settings the streams in `io` were opened from, as the resolver
    /// settled them, so a new chain is built at the rate they are running.
    live_settings: Option<Settings>,
    action: Option<Action>,
    opening: Option<Opening>,
    states: BTreeMap<NodeId, Vec<u8>>,
    counters: (u64, u64),
    last_audio: Instant,
    healthy_since: Instant,
    retries: u8,
    retry: Option<Instant>,
    /// Where a refused opening is going back to, kept because the first
    /// retreat may itself fail before it was ever applied, and the retries that
    /// follow it then have no other state to aim at.
    retreat: Option<(Settings, Vec<Card>)>,
    pub closing: bool,
    diagnostic: Option<String>,
    halted: bool,
    /// What each rack inside this rack last answered about its own jacks, and the
    /// revision it answered with, so that a change is a difference rather than a
    /// hunch: `(in, out, revision)` as the published numbers say them. A card
    /// that is not a rack never appears here — asking a gate for a rack's
    /// published numbers would be asking a question it cannot answer, and the
    /// answer to a question a plugin cannot answer is no answer, which is not
    /// news worth remembering.
    said: BTreeMap<NodeId, (f64, f64, f64)>,
    /// When the racks inside were last asked. CLAP has no door a plugin knocks on
    /// to say *my jacks just changed shape* — the port list answers about the
    /// layout the host selected, not about the row the operator just moved — so
    /// the outer rack reads the published numbers on its own beat, and this clock
    /// keeps the reading a quarter of a second behind a hand and three parameter
    /// reads per nested rack between hands, on a thread that is otherwise waiting.
    asked: Option<Instant>,
}
/// The gain staging a saved rack starts with: both wires of every instance the
/// file names, in dB, clamped back into the range a trim can hold. A file
/// written before trims existed names none and every wire starts at unity,
/// which is the gain that rack was running; a hand-edited value beyond the end
/// of the track is brought back to the end, so the number the rack reads out is
/// a number it can also show and the next save writes the file back sane.
fn remembered_trims(plugins: &[crate::SavedPlugin]) -> BTreeMap<(u64, bool), f32> {
    plugins
        .iter()
        .flat_map(|saved| {
            [
                ((saved.id, false), saved.gain_in),
                ((saved.id, true), saved.gain_out),
            ]
        })
        // `f32::clamp` passes a `NaN` straight through, and a `NaN` trim is a
        // meter with no white line and a gain the engine will not apply, so a
        // number that is not a number is treated as no record at all.
        .filter(|(_, db)| db.is_finite())
        .map(|(key, db)| (key, db.clamp(-crate::TRIM_DB, crate::TRIM_DB)))
        .collect()
}
/// The breaks a saved rack starts with: one entry per wire the file says the
/// operator left open. A file written before wires could break says nothing and
/// every wire starts closed, which is how every rack in existence was wired, so
/// nothing here has to guess what a missing record meant. There is nothing to
/// clamp either: a break is a bool, not a number a hand-edited file can put
/// past the end of a track.
fn remembered_opens(plugins: &[crate::SavedPlugin]) -> BTreeSet<(u64, bool)> {
    plugins
        .iter()
        .flat_map(|saved| {
            [
                ((saved.id, false), saved.open_in),
                ((saved.id, true), saved.open_out),
            ]
        })
        .filter(|(_, open)| *open)
        .map(|(key, _)| key)
        .collect()
}
/// The meters a saved rack left inverted, read the way
/// [`remembered_opens`] reads the switches: a set of the terminals holding
/// the operation, and nothing recorded where the meter passes on as written.
fn remembered_polarity(plugins: &[crate::SavedPlugin]) -> BTreeSet<(u64, bool)> {
    plugins
        .iter()
        .flat_map(|saved| {
            [
                ((saved.id, false), saved.invert_in),
                ((saved.id, true), saved.invert_out),
            ]
        })
        .filter(|(_, inverted)| *inverted)
        .map(|(key, _)| key)
        .collect()
}
/// The meters a saved rack left running hot, read the way
/// [`remembered_polarity`] reads the inversions: a set of the terminals
/// whose meter runs hot, and nothing recorded where the meter reads plain.
fn remembered_hot(plugins: &[crate::SavedPlugin]) -> BTreeSet<(u64, bool)> {
    plugins
        .iter()
        .flat_map(|saved| {
            [
                ((saved.id, false), saved.hot_in),
                ((saved.id, true), saved.hot_out),
            ]
        })
        .filter(|(_, hot)| *hot)
        .map(|(key, _)| key)
        .collect()
}
/// The gate a saved rack starts with, in dBFS. A file written before stubs had
/// a gate says nothing and the rack opens with the gate it ships — the level
/// that every stub was already resting behind. A hand-edited number is taken
/// as written, even one the dropdown does not offer, because a threshold is
/// only a comparison and the page shows whatever it reads; `NaN` and the
/// infinities are not comparisons, so they go back to the shipped default
/// rather than being saved out as a file the rack cannot read.
fn remembered_gate(db: f32) -> f32 {
    if db.is_finite() {
        db
    } else {
        crate::METER_GATE_DEFAULT_DB
    }
}
impl Runtime {
    /// A rack that owns its transport: it asks for devices, and the device's
    /// clock is the rack's. This is the standalone.
    pub fn new(settings: Settings) -> Self {
        Self::built(settings, Clock::Device)
    }
    /// A rack that is somebody else's plugin: the caller's `process` is the
    /// clock, the chain runs on a slot with no device behind it, and the two
    /// ends are what the document's cards ask for rather than what a device
    /// answers. The settings a hosted rack is built from name a rate, not a
    /// device — and nothing here writes a settings file, because a hosted rack's
    /// document belongs to whoever is holding it.
    pub fn hosted(settings: Settings) -> Self {
        Self::hosted_on(settings, GraphHandle::borrowed())
    }
    /// A hosted rack standing at a door its caller made.
    ///
    /// This is the shape a plugin needs. Whoever is holding the rack clones the
    /// handle it brings once, at the start, and drives that clone from its
    /// `process` for as long as the instance lives — a host's audio thread cannot
    /// be handed a new door every time the operator drops a card, and it cannot be
    /// told the old one is gone. Everything else about the arrangement is
    /// [`Runtime::hosted`]'s, including the answer to a stop, which the rack still
    /// gives itself on a thread its caller is not driving.
    pub fn hosted_on(settings: Settings, line: GraphHandle) -> Self {
        let mut runtime = Self::built(settings, Clock::Hosted);
        runtime.line = Some(line);
        runtime
    }
    fn built(settings: Settings, clock: Clock) -> Self {
        let mut runtime = Self {
            cards: Vec::new(),
            applied: Settings::default(),
            message: String::new(),
            levels: Arc::default(),
            // Two slots per plugin; a few hundred cards is ample headroom.
            wires: Arc::new(crate::routing::audio::WireLevels::new(512)),
            timings: Arc::new(crate::routing::audio::ProcessingTimes::new(256)),
            surg: Arc::new(crate::surg::Ward::new()),
            live_rate: 0.0,
            session: None,
            retired: None,
            editor_geometry: settings
                .preferences
                .plugins
                .iter()
                .filter_map(|p| p.editor.map(|g| (NodeId(p.id), g)))
                .collect(),
            persistence: crate::persistence::Persistence::new(settings.preferences.clone()),
            // The OUT jack's trim rides in the card trims' own map, under the
            // id no card can ever have, so a resumed rack starts the output
            // stage at the level it was left at. A file written before the
            // stage existed says 0 dB, which is what such a rack was already
            // running, and a hand-edited number is clamped and read the way
            // `remembered_trims` reads a card's. The IN jack's trim rides the
            // same map under the capture node's own id — 0 — with the input
            // half of the wire left unclaimed, exactly as the engine leaves it.
            trims: {
                let mut trims = remembered_trims(&settings.preferences.plugins);
                if settings.preferences.output_gain_db.is_finite() {
                    trims.insert(
                        (u64::MAX, false),
                        settings
                            .preferences
                            .output_gain_db
                            .clamp(-crate::TRIM_DB, crate::TRIM_DB),
                    );
                }
                if settings.preferences.input_gain_db.is_finite() {
                    trims.insert(
                        (0, true),
                        settings
                            .preferences
                            .input_gain_db
                            .clamp(-crate::TRIM_DB, crate::TRIM_DB),
                    );
                }
                trims
            },
            open_circuits: remembered_opens(&settings.preferences.plugins),
            inversions: {
                let mut flips = remembered_polarity(&settings.preferences.plugins);
                if settings.preferences.output_invert {
                    flips.insert((u64::MAX, false));
                }
                if settings.preferences.input_invert {
                    flips.insert((0, true));
                }
                flips
            },
            hot_meters: {
                let mut hot = remembered_hot(&settings.preferences.plugins);
                if settings.preferences.output_hot {
                    hot.insert((u64::MAX, false));
                }
                if settings.preferences.input_hot {
                    hot.insert((0, true));
                }
                hot
            },
            bypassed: settings
                .preferences
                .plugins
                .iter()
                .filter(|saved| saved.bypassed)
                .map(|saved| saved.id)
                .collect(),
            paused: settings
                .preferences
                .plugins
                .iter()
                .filter(|saved| saved.paused)
                .map(|saved| saved.id)
                .collect(),
            meter_gate_db: remembered_gate(settings.preferences.meter_gate_db),
            preset_name: settings.preferences.current_preset.clone(),
            preset_states: None,
            pending_preset: None,
            pre_load_states: None,
            persistence_path: None,
            host: None,
            clock,
            worker: None,
            stopping: None,
            io: None,
            idle: None,
            graph: None,
            line: None,
            graph_running: false,
            live_settings: None,
            action: None,
            opening: None,
            states: BTreeMap::new(),
            counters: (0, 0),
            last_audio: Instant::now(),
            healthy_since: Instant::now(),
            retries: 0,
            retry: None,
            retreat: None,
            closing: false,
            diagnostic: None,
            halted: false,
            said: BTreeMap::new(),
            asked: None,
        };
        runtime.action = Some(Action {
            settings,
            cards: Vec::new(),
            reply: None,
            rollback: false,
        });
        runtime
    }
    /// What the chain in play delays its caller by, in frames: the number a host
    /// delay-compensates against. Zero while no chain is up, which is the truth
    /// for a rack that is only a wire, and for one between chains.
    pub fn chain_latency(&self) -> usize {
        self.session
            .as_ref()
            .map_or(0, |session| session.latency_samples())
    }
    pub fn audio_running(&self) -> bool {
        match self.clock {
            Clock::Device => self.io.is_some() && (self.worker.is_some() || self.graph_running),
            // A borrowed chain has no streams to be the other half of the
            // answer: the chain is on its slot, and whether anyone is calling is
            // the caller's business, not a fault of the rack's.
            Clock::Hosted => self.graph_running,
        }
    }
    /// The route the rack is wired against, which is what the two endpoint
    /// cards are for: while streams run it is the settings they were opened
    /// from, and otherwise the configuration this process last opened — which
    /// at startup is the saved one, since asking the devices for it is the
    /// first thing a runtime does. A rack that has opened nothing yet reports
    /// the default route, because that is what it is wired against.
    pub fn route(&self) -> Route {
        self.route_of(self.live_settings.as_ref().unwrap_or(&self.applied))
    }
    /// The route a chain built from `settings` would be wired against: the
    /// device's answer for a rack that opens devices, the document's choice for
    /// a rack whose caller is a host. Both cards, the build and the canvas read
    /// it through here, so the two mouths can never disagree about what the
    /// rack's two ends are.
    fn route_of(&self, settings: &Settings) -> Route {
        match self.clock {
            Clock::Device => Route::of(settings),
            Clock::Hosted => Route::of_hosted(settings),
        }
    }
    /// The caller's door onto the chain: a handle that runs it
    /// ([`GraphHandle::drive`]) as many times per second as the caller's clock
    /// says, and reports whether the chain answered its stop.
    ///
    /// A hosted rack hands this out because its caller is a different party from
    /// its owner — a plugin body's `process` runs on the host's audio thread,
    /// while the thread that builds chains, services plugins and owns the
    /// editors stays the host's main thread. Cloning the handle is what lets both
    /// exist: the chain's handover is the same lock a driver's callback and a
    /// graphed rack have always shared, bounded by one block from either side.
    ///
    /// A rack that opened devices answers with `None`, whatever road its
    /// transport took. Its caller is the driver, and a second door onto that
    /// slot would be a way to hand the driver's frames to somebody else.
    pub fn line(&self) -> Option<GraphHandle> {
        match (self.clock, self.graph.as_ref()) {
            (Clock::Hosted, Some(handle)) => Some(handle.clone()),
            _ => None,
        }
    }
    /// The width conversions the engine makes for the cards as they are
    /// arranged right now, read back off the graph `chain` builds rather than
    /// guessed at from the cards. The canvas draws one circle per entry, so an
    /// arrangement that refuses to wire — a card on a wire too narrow for it —
    /// answers with no circles at all instead of a half-drawn rack.
    pub fn junctions(&self) -> Option<Vec<Junction>> {
        chain(&self.cards, self.route())
            .ok()
            .map(|(graph, _)| junctions(&graph))
    }
    pub fn busy(&self) -> bool {
        self.action.is_some() || self.opening.is_some() || self.stopping.is_some() || self.closing
    }
    /// Which road the open transport runs: `Some(true)` with the chain
    /// inside the device's own callback, `Some(false)` on the worker, and
    /// `None` when no transport is open to have a road.
    pub(crate) fn graphed(&self) -> Option<bool> {
        self.io.as_ref().map(|_| self.graph.is_some())
    }
    /// The transport faults since the devices were opened, as
    /// `(overflows, dropouts, spill, gaps)`: input frames the capture
    /// callbacks threw away because the worker had not drained the ring;
    /// output frames the device received as silence because the worker's
    /// ring ran dry; input frames that stood above the allowance the
    /// transport may honestly be late by and were discarded oldest-first
    /// as what overflowed it; on a graphed transport only, frames played as
    /// silence because their input never arrived. Zero while no devices
    /// run. The master meter's tooltip wears them all beside the graph's
    /// overrun count, because an overrun absorbed by the ring is jitter
    /// and these are the parts that were actually lost. The status
    /// sentence wears the pair a listener can hear: `spilled` is the third
    /// number, and `dry` is the second plus the fourth — the two silences
    /// no road can both make, since the worker's ring cannot arrive short
    /// and the graphed chain keeps no ring to run dry.
    pub(crate) fn transport_faults(&self) -> (u64, u64, u64, u64) {
        self.io.as_ref().map_or((0, 0, 0, 0), |io| {
            (
                io.counters.overflows.load(Ordering::Acquire),
                io.counters.dropouts.load(Ordering::Acquire),
                io.counters.spill.load(Ordering::Acquire),
                io.counters.gaps.load(Ordering::Acquire),
            )
        })
    }
    /// The output ring's margin between the chain and silence, as
    /// `(frames, lowest lately, highest lately, cushion)`: what stood
    /// readable in the ring when the device last came around, the lowest and
    /// highest that reading reached in the transport's current window, and
    /// the standing cushion the transport steers back toward — the
    /// denominator that makes the first three mean the same thing at every
    /// buffer size. `None` where no such ring is being watched: no transport
    /// open, or the graphed road, whose chain answers the device directly and
    /// keeps no queue to run dry.
    ///
    /// This is the number a crack in the audio is asked about first — a
    /// smoothed DSP load can read idle while one late block in a thousand
    /// drains this ring toward zero, and the dropouts counter only speaks
    /// after the ring already did. The high is asked about second, and it is
    /// the other complaint's witness: a fill standing at twice the cushion is
    /// twice the latency the dial promises, which on the fixed cushion's road
    /// is measured as it arrives and then trimmed away, so nothing but this
    /// reading remembers it. The reading is the callback's own last word,
    /// written in the same callback that bumps the transport's block count:
    /// while the device is calling, it is current to one block, and when the
    /// transport goes the `io` it is read from goes with it.
    pub(crate) fn output_fill(&self) -> Option<(u64, u64, u64, u64)> {
        let io = self.io.as_ref()?;
        if self.graph.is_some() {
            return None;
        }
        // A callback that never had a monitor to ask has published no
        // cushion, and a fill without its denominator is a frame count
        // that means different things at different settings. Better the
        // honest em dash.
        let cushion = io.counters.out_cushion.load(Ordering::Acquire);
        if cushion == 0 {
            return None;
        }
        Some((
            io.counters.out_fill.load(Ordering::Acquire),
            io.counters.out_worst.load(Ordering::Acquire),
            io.counters.out_high.load(Ordering::Acquire),
            cushion,
        ))
    }
    /// What the fixed cushion threw away rather than play late, as
    /// `(frames, callbacks)`: audio the chain had already made which stood
    /// above the chosen queue, and how many times a callback had to end that.
    /// The mirror of the dropouts the master's tooltip wears — those count
    /// audio the ring never had, these count audio it held past the latency
    /// the dial promises — and the pair to read beside the dry tally when
    /// the ear says the sound is dragging while the dial still says 2.7 ms.
    /// Zero on a road with no fixed cushion to overstep, and on one that is
    /// healthy.
    pub(crate) fn output_surplus(&self) -> (u64, u64) {
        self.io.as_ref().map_or((0, 0), |io| {
            (
                io.counters.surplus.load(Ordering::Acquire),
                io.counters.resyncs.load(Ordering::Acquire),
            )
        })
    }
    /// Times the worker's sleep ran its full backstop rather than
    /// waking on the transport's bell: the wake path's own witness.
    /// Beside a running transport this should never move — every block
    /// ends in a ring of the bell, so a sleep that ran out is a bell
    /// that went unanswered, and this is where that would first show.
    /// A stopped or silent transport walks it up at the backstop's
    /// pace and is only saying that nothing arrived.
    pub(crate) fn backstops(&self) -> u64 {
        self.io
            .as_ref()
            .map_or(0, |io| io.counters.backstops.load(Ordering::Acquire))
    }
    /// The input ring's backlog between the device and the chain, as
    /// `(frames, highest lately, allowance)`: what stood readable when the
    /// capture callback last came around, the highest that reading reached
    /// in the transport's current window, and the ceiling the transport
    /// spills past. This is the other half of the latency the dial owes:
    /// the output ring's fill says how late the machine agreed to be, and
    /// audio standing here is late *besides* that — a chain sagging by a
    /// block and a half inside its allowance is heard late, and the reading
    /// is what keeps that honest rather than a number the panel does not
    /// show. The capture callback publishes it, not the worker: a stalled
    /// worker is a gauge that stopped moving, and the backlog is the thing
    /// to see while that is true. `None` where no capture has published a
    /// backlog to read against: no transport open, or the graphed road,
    /// whose chain answers the device directly.
    pub(crate) fn input_backlog(&self) -> Option<(u64, u64, u64)> {
        let io = self.io.as_ref()?;
        if self.graph.is_some() {
            return None;
        }
        // A backlog without its allowance is a frame count that means a
        // different depth at every buffer size, same rule as the ring row.
        let allowance = io.counters.in_allowance.load(Ordering::Acquire);
        if allowance == 0 {
            return None;
        }
        Some((
            io.counters.in_fill.load(Ordering::Acquire),
            io.counters.in_high.load(Ordering::Acquire),
            allowance,
        ))
    }
    /// Stand in for a rack whose chain came up. `Runtime::new` starts with the
    /// action that would bring the chain up, and [`Runtime::busy`] reads that as
    /// a chain still on its way — the one state in which the rack will not build
    /// an editor for anything. Only a test needs to claim that without a DSP
    /// worker to have brought the chain up.
    #[cfg(all(test, windows))]
    pub(crate) fn chain_is_up(&mut self) {
        self.action = None;
    }
    pub fn apply(&mut self, settings: Settings) -> Result<Receiver<Result<(), String>>, String> {
        if self.busy() {
            return Err("Audio configuration is already changing".into());
        }
        let (reply, receiver) = bounded(1);
        self.retries = 0;
        self.retry = None;
        self.diagnostic = None;
        self.halted = false;
        self.begin(Action {
            settings,
            cards: self.cards.clone(),
            reply: Some(reply),
            rollback: false,
        });
        Ok(receiver)
    }
    /// Adopt a new arrangement, or refuse it where it stands. The engine
    /// never inserts a conversion between two neighbouring cards — a wire
    /// with no node on it has one width — so an arrangement the wiring
    /// cannot honour, a mono card dropped onto a stereo wire for one, is
    /// answered here at the drop instead of at the next device open: the
    /// name and the wire go into `message` for the canvas to show, the
    /// rack keeps the last arrangement that did wire, and whatever it was
    /// making keeps making. Device open refuses the same shapes for the
    /// settings route, so the check below is the same complaint heard one
    /// step earlier rather than a second rule.
    /// Returns whether the rack took the roster. It does not take it while the
    /// engine is still busy with the previous edit, or when the roster cannot
    /// be wired; in both cases `message` says why. The answer is for the
    /// history, which must not remember a change the rack refused to make.
    pub fn edit(&mut self, cards: Vec<Card>) -> bool {
        if self.busy() {
            return false;
        }
        let cards = match flow(&cards).and_then(|root| arrange_flow(cards, root)) {
            Ok(cards) => cards,
            Err(error) => {
                self.message = error;
                return false;
            }
        };
        if let Err(error) = refuse(chain(&cards, self.route()), &cards) {
            self.message = error;
            return false;
        }
        self.halted = false;
        self.retries = 0;
        self.begin(Action {
            settings: self.applied.clone(),
            cards,
            reply: None,
            rollback: false,
        });
        true
    }
    fn begin(&mut self, action: Action) {
        // The editors stay where they are. A roster edit used to shut every one
        // of them here because it threw away every plugin instance and a CLAP
        // editor cannot outlive its instance; the instances this edit does not
        // touch now go forward into the new chain, so there is nothing of theirs
        // to close. The ones it does replace are closed in `Windows::service`,
        // on the frame the new chain arrives with them.
        self.message = "Stopping audio…".into();
        self.retry = None;
        if let Some(session) = &self.session {
            session.request_stop();
        }
        // The belt for a chain that will never hear the request: a live
        // callback answers `request_stop` from inside the next block, and the
        // action gate below will not build the new chain over a slot it still
        // counts as running. Which block answers, and who runs it, is the
        // clock's business.
        if self.graph_running
            && let Some(handle) = &self.graph
        {
            match self.clock {
                // A transport whose callbacks have stopped delivering has no
                // next block to answer in. Same silence the heartbeat watchdog
                // already calls dead.
                Clock::Device if self.last_audio.elapsed() > Duration::from_secs(3) => {
                    drop(handle.reclaim());
                    self.graph_running = false;
                }
                // A borrowed chain has no clock to run dry: its caller is a host
                // whose transport may simply be stopped, which is not a dead
                // chain and must not be called one. So the rack runs the block
                // that answers the ask itself, over nothing — the same
                // zero-frame call an audio-off rack makes to hand its graph
                // back — and a caller that is in fact driving loses one block to
                // the lock and nothing else. Only ever reached with an edit
                // already waiting, which is the one moment a hosted chain is
                // allowed to be taken off its caller's clock.
                Clock::Hosted => {
                    let (mut nothing, mut also_nothing) = ([0.0f32; 0], [0.0f32; 0]);
                    handle.drive(&[], &[], &mut nothing, &mut also_nothing);
                    drop(handle.reclaim());
                    self.graph_running = false;
                }
                _ => {}
            }
        }
        self.action = Some(action);
    }
    pub fn close(&mut self) {
        // Quitting is the one interruption nothing survives, so the instances
        // parked for a chain that will never be built go here, editors first.
        for session in [&mut self.session, &mut self.retired].into_iter().flatten() {
            session.close_editors();
        }
        self.retired = None;
        self.closing = true;
        self.retry = None;
        if let Some(session) = &self.session {
            session.request_stop();
        }
    }
    /// A hosted rack's caller standing down: bring the chain to rest now, on a
    /// thread the caller is not using to drive.
    ///
    /// A chain normally comes down the way every chain does — `request_stop`,
    /// and the next block says so from inside the callback. A caller that has
    /// stopped calling has no next block, and a host that is finished with a
    /// plugin wants its instances gone before it forgets the plugin exists. So
    /// the rack answers the ask itself, over a block of nothing, and takes the
    /// pieces back on the thread that owns the plugins. That is legal exactly
    /// where the caller is known not to be driving: after the host has left
    /// `process`, or in a rack a test thread both owns and calls.
    ///
    /// A rack that opened devices does nothing: its caller is a driver, and the
    /// arrangement there is already written down — request the stop, keep
    /// servicing, and the callback answers or the transport is declared dead.
    pub fn stop_line(&mut self) {
        if self.clock != Clock::Hosted {
            return;
        }
        if let Some(session) = &self.session {
            session.request_stop();
        }
        if let Some(handle) = &self.graph {
            let (mut nothing, mut also_nothing) = ([0.0f32; 0], [0.0f32; 0]);
            handle.drive(&[], &[], &mut nothing, &mut also_nothing);
            drop(handle.reclaim());
            self.graph_running = false;
        }
        // The line goes with the chain. What is left of it is a lock and two
        // flags, and a rack that owes nobody a chain owes nobody a door either:
        // `stopped` is what a caller that has stood down gets to ask, and the
        // next `apply` will ask for a line again. A rack that was put at a door of
        // its caller's making is the exception it looks like: `line` keeps that one
        // alive, so the next chain stands behind the same door the caller is still
        // driving, which is the only door that caller can be given.
        drop(self.graph.take());
        if let Some(session) = &mut self.session {
            let _ = session.service();
            if let Ok(states) = session.snapshot() {
                self.states.extend(states);
            }
        }
        // The chain came down and its plugins came with it, as they do for every
        // other way a chain ends: a settle is how the caller stops calling, not
        // a statement that the rack is finished with the plugins it holds.
        self.park();
    }
    pub fn stopped(&self) -> bool {
        self.worker.is_none()
            && self.stopping.is_none()
            && self.opening.is_none()
            && self.io.is_none()
            && self.graph.is_none()
    }
    /// Take the session off the running chain and hold it for the one on its way.
    ///
    /// Every roster edit brings the chain down, and the session that was running
    /// it holds the plugin instances — with their parameters, their state and the
    /// editors the user opened. Handing them to `LiveSession::reusing` is what
    /// lets the plugins an edit did not touch stay the same plugins, so a chain
    /// that comes down is never thrown away while a parked one is still waiting:
    /// the two are only in play together when the parked one is all that is left
    /// of those plugins, which is exactly the lot worth carrying.
    fn park(&mut self) {
        if let Some(session) = self.session.take() {
            // A load on its way does not want this chain's instances: the
            // preset names byte-states for every plugin it carries, and the
            // build refuses a carried instance for exactly that reason.
            // Parking them anyway would hold plugins no chain adopts until
            // some later edit dropped them.
            if self.preset_states.is_some() {
                drop(session);
            } else {
                self.retired = Some(session);
            }
        }
    }
    pub fn tick(&mut self) {
        retirement::poll();
        let mut native_error = None;
        if self.stopping.as_ref().is_some_and(JoinHandle::is_finished) {
            if self.stopping.take().unwrap().join().is_err() {
                self.diagnostic = Some("Plugin retirement worker panicked".into());
                self.message = "Audio off — plugin retirement worker panicked".into();
            }
            if let Some(session) = &mut self.session
                && let Err(error) = session.service()
            {
                self.diagnostic = Some(error.clone());
                self.message = error;
            }
        }
        if let Some(session) = &mut self.session
            && let Err(error) = session.service()
        {
            native_error = Some(error);
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            if let Some(worker) = self.worker.take() {
                // The rings come back with the owner that stops. Keeping them
                // is what lets the next chain have them without the rack
                // having to ask the device for anything at all.
                match worker.join() {
                    Ok(endpoints) => self.idle = Some(endpoints),
                    Err(_) => native_error = Some("Audio DSP worker panicked".into()),
                }
            }
            if let Some(session) = &mut self.session {
                if let Err(error) = session.service() {
                    native_error = Some(error);
                }
                match session.snapshot() {
                    Ok(states) => self.states.extend(states),
                    Err(error) => native_error = Some(error),
                }
            }
            // The chain came down because its DSP owner stopped. The plugins are
            // not gone with it.
            self.park();
            if self.action.is_none() && !self.closing && !self.halted {
                self.recover(
                    native_error
                        .take()
                        .unwrap_or_else(|| "Plugin requested an audio restart".into()),
                    None,
                );
            }
        }
        // The graphed transport's whole worker-exit story, with the roles
        // exchanged: the chain said from inside the callback that it is
        // done (or died there — the `Pull` caught it and says which), and
        // the reclaim is the join. The callback holds the chain's lock
        // only while it is running it, so by the time `reclaim` returns,
        // no driver thread has any claim on these plugin instances, and
        // they drop here, on the thread that owns them, while the driver
        // keeps cycling silence for whoever comes next.
        if self.graph_running && self.graph.as_ref().is_some_and(|handle| handle.finished()) {
            let panicked = self.graph.as_ref().is_some_and(|handle| handle.panicked());
            if let Some(handle) = &self.graph {
                drop(handle.reclaim());
                self.graph_running = false;
            }
            if let Some(session) = &mut self.session {
                if let Err(error) = session.service() {
                    native_error = Some(error);
                }
                match session.snapshot() {
                    Ok(states) => self.states.extend(states),
                    Err(error) => native_error = Some(error),
                }
            }
            self.park();
            if self.action.is_none() && !self.closing && !self.halted {
                self.recover(
                    native_error.take().unwrap_or_else(|| {
                        if panicked {
                            "The audio chain panicked inside the device callback".into()
                        } else {
                            "Plugin requested an audio restart".into()
                        }
                    }),
                    None,
                );
            }
        }
        // A thread that was asked for devices and never comes back holds
        // `busy()`, and every interaction the window offers waits behind it:
        // the dropped files first, then the settings page, then an editor.
        // Twenty seconds is far past any driver that is merely slow — this
        // machine's ASIO driver answers in half of one — and short enough that
        // a wedged one cannot keep the application. The thread is left to
        // itself: its sender has gone, and whatever it opens is parked.
        if self
            .opening
            .as_ref()
            .is_some_and(|opening| opening.since.elapsed() > OPENING_LIMIT)
        {
            let opening = self.opening.take().unwrap();
            let text = format!(
                "Audio off — opening the devices gave up after {} seconds",
                OPENING_LIMIT.as_secs()
            );
            if let Some(reply) = opening.action.reply {
                let _ = reply.send(Err(text.clone()));
            }
            if self.closing {
                self.message = text;
            } else {
                self.recover(
                    text,
                    Some((&opening.action.settings, &opening.action.cards)),
                );
            }
        }
        if self.closing {
            // A closing rack does not wait for a graphed chain to be idle:
            // the reclaim itself is the handback — lock-guarded, bounded by
            // one block — and with a device that may have stopped
            // delivering, it is the only acknowledgement there will ever
            // be. The transport keeps cycling silence at nothing until the
            // streams go, a few lines below.
            if let Some(handle) = &self.graph {
                drop(handle.reclaim());
                self.graph_running = false;
            }
            if self.worker.is_none() && self.stopping.is_none() {
                // Collect the handles the reclaim left in the ring before
                // the session that serves them goes with the rest.
                if let Some(session) = &mut self.session {
                    let _ = session.service();
                }
                self.persist();
                self.session = None;
                self.retired = None;
                self.action = None;
                if let Some(io) = self.io.take() {
                    let idle = self.idle.take();
                    let graph = self.graph.take();
                    self.live_settings = None;
                    std::thread::spawn(move || {
                        drop(graph);
                        drop(idle);
                        drop(io);
                    });
                } else if self.graph.is_some() {
                    // A hosted rack's line is a lock and two flags with no
                    // driver behind it, so it goes right here with everything
                    // else. The law about never releasing a driver from the
                    // thread that is watching the clock has nothing to say
                    // about something that was never a driver.
                    drop(self.graph.take());
                }
            }
            if let Some(opening) = &self.opening {
                match opening.result.try_recv() {
                    Ok(result) => {
                        drop(result);
                        self.opening = None;
                    }
                    Err(crossbeam::channel::TryRecvError::Disconnected) => self.opening = None,
                    _ => {}
                }
            }
            return;
        }
        if let Some(io) = &self.io {
            let counters = (
                io.counters.input.load(Ordering::Acquire),
                io.counters.output.load(Ordering::Acquire),
            );
            if counters.0 != self.counters.0 && counters.1 != self.counters.1 {
                self.last_audio = Instant::now();
                self.counters = counters;
            }
            let error = io.failure().or_else(|| {
                (self.last_audio.elapsed() > Duration::from_secs(3))
                    .then(|| "Audio devices stopped delivering input/output callbacks".into())
            });
            if let Some(error) = error
                && self.action.is_none()
                && self.opening.is_none()
            {
                self.recover(error, None);
            }
            if self.healthy_since.elapsed() > Duration::from_secs(10)
                && self.last_audio.elapsed() < Duration::from_secs(1)
            {
                self.retries = 0;
            }
        }
        if let Some(deadline) = self.retry
            && Instant::now() >= deadline
            && !self.busy()
        {
            self.retry = None;
            let (settings, cards) = self
                .retreat
                .clone()
                .unwrap_or_else(|| (self.applied.clone(), self.cards.clone()));
            self.begin(Action {
                settings,
                cards,
                reply: None,
                rollback: true,
            });
        }
        if self.worker.is_none()
            && self.stopping.is_none()
            // The graphed chain stands in for the worker at this gate: an
            // edit lands when nothing is mid-chain, and a running chain is
            // mid-chain until its stop is acknowledged from inside the
            // callback — the block above that takes it back.
            && !self.graph_running
            && self.opening.is_none()
            && let Some(action) = self.action.take()
        {
            if let Some(session) = &mut self.session {
                let _ = session.service();
                if let Ok(states) = session.snapshot() {
                    self.states.extend(states);
                }
            }
            // The chain comes down here, and its plugins come with it into
            // `retired` rather than out of the process: the ones the action does
            // not touch are about to be asked for by name.
            self.park();
            // Dropping a plugin onto a rack that is making sound changes the
            // chain, and the transport is not part of the chain: it carries
            // frames between two rings that the DSP owner on this thread feeds
            // and empties. So when the settings this action carries are the
            // ones the running streams were opened from, the streams answer the
            // action themselves. Nothing is stopped, freed or reloaded, which is
            // the point: releasing a driver while a library is being loaded into
            // the same process has this rack faulting inside the module that was
            // released, at one fixed instruction, for every plugin it can load.
            let reuse = self.io.is_some()
                && self.live_settings.is_some()
                // A worker-path reuse needs the rings back from its last
                // owner; a graphed one needs the slot to be resting — the
                // same "nothing is mid-chain" condition, read from the
                // owner each road has.
                && (self.idle.is_some() || (self.graph.is_some() && !self.graph_running))
                && same_devices(&self.applied, &action.settings);
            let (sender, result) = bounded(1);
            if self.clock == Clock::Hosted {
                // Nothing to ask a device for, and no thread to ask it with. A
                // hosted rack's line is a slot with nothing behind it, made on
                // the spot, and the answer goes into the same channel the
                // reuse path has always answered into: an open is an open,
                // whether it took a driver's time or none.
                //
                // The old chain is off its slot already — `begin` answered its
                // stop a beat ago, or the rack has never had a chain — so what
                // is left of that slot is a lock and two flags, and they die
                // here on the thread that made them rather than on the one that
                // drops a driver. Nor is there a reuse to consider: a device's
                // transport costs a driver to reopen, which is why a roster edit
                // keeps one, while a borrowed slot costs nothing and the chain
                // on it has to be rebuilt either way.
                drop(self.graph.take());
                self.live_settings = None;
                let _ = sender.send(Ok(Opened::Borrowed {
                    // The door this rack was put at, if it was put at one; a rack
                    // that was only ever asked to be hosted makes its own, and
                    // that door is the one `line()` hands out.
                    handle: self.line.clone().unwrap_or_else(GraphHandle::borrowed),
                    settings: action.settings.clone(),
                }));
                self.message = "Building the chain…".into();
            } else if reuse {
                let opened = match (
                    self.io.take(),
                    self.idle.take(),
                    self.graph.take(),
                    self.live_settings.take(),
                ) {
                    (Some(io), Some(rings), None, Some(resolved)) => Ok(Opened::Device {
                        io,
                        line: Line::Rings(rings),
                        settings: resolved,
                    }),
                    (Some(io), None, Some(handle), Some(resolved)) => Ok(Opened::Device {
                        io,
                        line: Line::Graph(handle),
                        settings: resolved,
                    }),
                    // Unreachable while `reuse` is the only door: streams
                    // without an owner to hand back are not reuse, they are
                    // a hole in this file's bookkeeping, and saying so
                    // beats re-opening devices that are already open.
                    _ => Err("Internal audio state was lost".into()),
                };
                let _ = sender.send(opened);
                self.message = "Rebuilding the chain…".into();
            } else {
                let old = self.io.take();
                let idle = self.idle.take();
                // The graphed pair of the same hand-back: take the chain off
                // the old slot here, on this thread, where dropping plugin
                // instances is legal. Left to go with the transport, the
                // last reference to the slot would land in the device-close
                // thread's hands, and the instances would die there.
                let graph = self.graph.take();
                if let Some(handle) = &graph {
                    drop(handle.reclaim());
                    self.graph_running = false;
                }
                self.live_settings = None;
                let settings = action.settings.clone();
                self.message = "Opening audio devices…".into();
                std::thread::spawn(move || {
                    drop(old);
                    drop(idle);
                    drop(graph);
                    let result = (|| {
                        let backend = settings.backend.as_deref().unwrap_or("dummy");
                        if backend == "dummy" {
                            return Ok(Opened::Silent);
                        }
                        let snapshot = nice_common::devices::snapshot(
                            backend,
                            settings.input_device.as_deref(),
                            settings.output_device.as_deref(),
                        );
                        let resolved = snapshot.resolve_settings(&settings)?;
                        // One clock, one block, both directions: the chain
                        // can ride the driver's callback — unless the
                        // operator has counted out a cushion, which keeps
                        // that one clock and moves the chain to a thread
                        // of ours with exactly that many blocks standing
                        // between it and the driver. Anything two-clock —
                        // different devices, different rates — and the
                        // elastic worker is the transport that fits.
                        let (io, line) = if let Some(blocks) =
                            nice_common::audio_io::cushion_requested(&resolved)
                        {
                            let (io, endpoints) =
                                nice_common::audio_io::open_cushioned(&resolved, blocks)?;
                            (io, Line::Rings(endpoints))
                        } else if nice_common::audio_io::graph_eligible(&resolved) {
                            let (io, handle) = nice_common::audio_io::open_graphed(&resolved)?;
                            (io, Line::Graph(handle))
                        } else {
                            let (io, endpoints) = nice_common::audio_io::open(&resolved)?;
                            (io, Line::Rings(endpoints))
                        };
                        Ok(Opened::Device {
                            io,
                            line,
                            settings: resolved,
                        })
                    })();
                    if let Err(crossbeam::channel::SendError(Ok(Opened::Device { io, .. }))) =
                        sender.send(result)
                    {
                        // The rack stopped waiting and took the receiver with it.
                        // Whatever this thread went on to open is not its to hand
                        // back, and dropping the streams here would release a driver
                        // from a thread nobody is watching, so they are kept instead.
                        ABANDONED
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(io);
                    }
                });
            }
            self.opening = Some(Opening {
                result,
                action,
                since: Instant::now(),
            });
        }
        let result = self
            .opening
            .as_ref()
            .and_then(|opening| match opening.result.try_recv() {
                Ok(result) => Some(result),
                Err(crossbeam::channel::TryRecvError::Disconnected) => {
                    Some(Err("Audio setup worker stopped".into()))
                }
                Err(crossbeam::channel::TryRecvError::Empty) => None,
            });
        if let Some(result) = result {
            let opening = self.opening.take().unwrap();
            // The word of a load, if one is waiting, is the last word: what
            // the stopped chain reported of its plugins is replaced rather
            // than allowed to outrank the file, and the instances that chain
            // offered are refused for this one build — the plugins a preset
            // names come back as the file saved them, which is what `park`
            // already guessed when it let the coming-down chain go.
            let load = self.preset_states.is_some();
            let states = match self.preset_states.take() {
                Some(file) => {
                    self.pre_load_states = Some(std::mem::replace(&mut self.states, file.clone()));
                    file
                }
                None => self.states.clone(),
            };
            let retired = if load {
                drop(self.retired.take());
                None
            } else {
                self.retired.take()
            };
            let prepared = result.and_then(|opened| {
                // Three answers, one build. What differs between them is where
                // the frames will come from, whether anything has to be handed
                // back if the build fails, and who names the rate — so the
                // answer says those three things and everything below is shared
                // by all three roads.
                let (io, line, resolved, rate) = match opened {
                    // Retain inactive instances for controls even with audio off.
                    Opened::Silent => {
                        let route = Route::of(&opening.action.settings);
                        let (graph, bindings) =
                            refuse(chain(&opening.action.cards, route), &opening.action.cards)?;
                        let (session, mut audio) = LiveSession::reusing(
                            retired, &graph, &bindings, 48000.0, BLOCK, &states,
                        )?;
                        session.request_stop();
                        self.stopping = Some(std::thread::spawn(move || {
                            let _ = audio.process(&[], &mut [], 0);
                        }));
                        self.session = Some(session);
                        return Ok(());
                    }
                    Opened::Device { io, line, settings } => {
                        // The resolver's answer is the rate the streams run at,
                        // which is the only rate a chain built against them can
                        // be built at.
                        let rate = settings.sample_rate.unwrap() as f64;
                        (Some(io), line, settings, rate)
                    }
                    // A borrowed line has no device to answer with a rate, so the
                    // caller names one in its settings — the rate its own clock
                    // runs at. A caller that named none is asking for the rate an
                    // audio-off rack is built at, which is a rack that answers
                    // controls and editors and waits for a block to arrive.
                    Opened::Borrowed { handle, settings } => {
                        let rate = settings.sample_rate.unwrap_or(48_000.0) as f64;
                        (None, Line::Graph(handle), settings, rate)
                    }
                };
                let route = self.route_of(&resolved);
                let (graph, bindings) =
                    refuse(chain(&opening.action.cards, route), &opening.action.cards)?;
                let (session, mut audio) =
                    match LiveSession::reusing(retired, &graph, &bindings, rate, BLOCK, &states) {
                        Ok(built) => built,
                        // The transport is not what failed. Handing it back rather
                        // than letting it go here is the same release the rack
                        // avoids everywhere else, and the rollback two lines below
                        // is about to ask for those devices again.
                        Err(error) => {
                            self.io = io;
                            match line {
                                Line::Rings(endpoints) => self.idle = Some(endpoints),
                                Line::Graph(handle) => self.graph = Some(handle),
                            }
                            self.live_settings = Some(resolved);
                            return Err(error);
                        }
                    };
                // Register the wire meters before the plan crosses to the DSP
                // thread. The attach resets the table, which is safe here
                // because `park` joined the previous worker earlier in this
                // same tick, so no publish can still be in flight.
                audio.attach_wire_levels(self.wires.clone());
                for card in &opening.action.cards {
                    self.wires.set_bypassed(card.id, self.bypassed(card.id.0));
                    self.wires.set_paused(card.id, self.paused(card.id.0));
                }
                self.restate_wires(&opening.action.cards);
                audio.attach_processing_times(self.timings.clone(), rate);
                // The ward rides every chain the way the wire table does:
                // a disarmed lens costs the walk a relaxed load per node
                // per block, and an armed one keeps measuring straight
                // through rebuilds — except a rebuild at a new rate,
                // which retires the session, since a period of the wrong
                // clock is a wrong number that looks right.
                audio.attach_audition(self.surg.clone());
                self.surg.rebase(rate);
                self.live_rate = rate;
                match line {
                    Line::Rings(endpoints) => {
                        self.worker = Some(spawn_dsp(audio, endpoints, self.levels.clone(), route));
                    }
                    Line::Graph(handle) => {
                        // The chain goes onto the callback's thread by way of
                        // the slot. A graphed transport has been cycling silence
                        // since it opened and takes this block as its next; a
                        // borrowed slot has been silent because nothing has ever
                        // been on it, and waits for a caller that has not
                        // started calling yet. Either way the rack's side of the
                        // handover is the same: install, and count the chain as
                        // running until somebody drives its stop out of it.
                        handle.install(Box::new(GraphedDsp::new(
                            audio,
                            self.levels.clone(),
                            route,
                        )));
                        self.graph_running = true;
                        self.graph = Some(handle);
                    }
                }
                self.session = Some(session);
                self.io = io;
                self.live_settings = Some(resolved);
                self.last_audio = Instant::now();
                self.healthy_since = Instant::now();
                self.counters = (0, 0);
                Ok(())
            });
            match prepared {
                Ok(()) => {
                    self.applied = opening.action.settings;
                    self.cards = opening.action.cards;
                    self.retreat = None;
                    if let Some(name) = self.pending_preset.take() {
                        // The chain a load asked for is running: the name it
                        // was saved under becomes the rack's, and the bytes
                        // it began with stay the rack's memory — what the
                        // plugins report from their blocks will re-extend
                        // them, as they always do, from the picture the
                        // preset put there.
                        self.preset_name = name;
                        self.pre_load_states = None;
                    }
                    self.states
                        .retain(|id, _| self.cards.iter().any(|card| card.id == *id));
                    self.message = if self.audio_running() {
                        "Audio running".into()
                    } else {
                        "Audio off — choose a backend in settings".into()
                    };
                    if opening.action.rollback
                        && let Some(error) = &self.diagnostic
                    {
                        self.message = format!("{} — {error}", self.message);
                    }
                    if let Some(reply) = opening.action.reply {
                        let _ = reply.send(Ok(()));
                    }
                }
                Err(error) => {
                    // A load whose chain never came up did not happen: the
                    // name stays unwritten, and the byte-states the file
                    // replaced come back, so the roster this rack rolls
                    // back to is restored with what its plugins actually
                    // held rather than a preset half-applied to cards that
                    // never arrived.
                    if self.pending_preset.take().is_some()
                        && let Some(before) = self.pre_load_states.take()
                    {
                        self.states = before;
                    }
                    self.message = error.clone();
                    self.diagnostic = Some(error.clone());
                    if let Some(reply) = opening.action.reply {
                        let _ = reply.send(Err(error));
                    }
                    if opening.action.rollback {
                        if self.retries < 3 {
                            self.retries += 1;
                            self.retry = Some(Instant::now() + Duration::from_secs(1));
                        }
                    } else {
                        self.retreat_to(&opening.action.settings, &opening.action.cards);
                    }
                }
            }
        }
        // What the racks inside this rack say about their own jacks, followed on
        // this rack's own beat. See [`Runtime::follow_the_racks_inside`].
        self.follow_the_racks_inside();
        if !self.busy() && self.persistence.due() {
            self.persist();
        }
    }
    /// Ask one card what its DSP solver has cost lately, as
    /// `(steps per tick, worst tick)` in plain passes. A plugin that keeps a
    /// solver answers it the way a nested rack publishes its widths: two
    /// hidden parameters, [`crate::PUBLISHED_SOLVER_LOAD`] and
    /// [`crate::PUBLISHED_SOLVER_PEAK`], named on the wire and read by the
    /// one host that knows to ask. A card whose plugin carries no such
    /// parameters answers `None` — the honest answer of a closed-form
    /// circuit — and so does one that answers zero on both, because a
    /// solver at rest and no solver at all say the same thing to a ledger:
    /// nothing to show. The parameters travel normalized, the way every
    /// CLAP value does, so the pass cap published beside the names is what
    /// turns the wire's share back into the steps the solver actually paid.
    pub(crate) fn solver_ledger(&mut self, id: NodeId) -> Option<(f32, f32)> {
        let session = self.session.as_mut()?;
        let load = session.parameter(id, crate::PUBLISHED_SOLVER_LOAD)?;
        let peak = session.parameter(id, crate::PUBLISHED_SOLVER_PEAK)?;
        let ledger = (
            (load * crate::SOLVER_PASS_CAP) as f32,
            (peak * crate::SOLVER_PASS_CAP) as f32,
        );
        (load > 0.0 || peak > 0.0).then_some(ledger)
    }
    /// Ask every rack inside this rack what its jacks are, and follow the answer.
    ///
    /// A rack inside a rack publishes its ends as three hidden numbers, because
    /// a plugin has no other way to tell its host that its buses changed shape:
    /// the port list answers about the layout the host selected, not about the
    /// row the operator has just moved ([`crate::PUBLISHED_IN_WIDTH`]). This is
    /// the reading end. On its beat, the outer rack asks each card whose class
    /// says it is a rack those three questions, and acts on what comes back.
    ///
    /// A width the wires already carry is silence, and nothing moves. A width
    /// they do not carry is put to the card with [`Card::take_pair`] — the plugin
    /// answers whether it knows a bus of that pairing, as it always has — and
    /// then to the plan with [`seat`], which is the very door a drop walks: a
    /// wire that can fold to the new width folds and says so in [`folded`]'s
    /// words, and a wire that cannot is refused in the engine's own sentence,
    /// naming the card, with the arrangement that was working left in place. The
    /// announcement, or the refusal, goes on `message` either way, because a
    /// rack whose wires moved for reasons nobody can see is a rack that hid
    /// something. What moves is the wiring between this rack's jacks and its
    /// cards; the jacks themselves belong to whoever is holding the rack — a
    /// selected layout is not something a plugin may take back — so an outer
    /// rack whose ends now differ from its own carries the narrower channel on
    /// the pair it promised, the way it has always carried one channel on two
    /// hands.
    ///
    /// A revision that moved without a width moving is a nested document edited
    /// behind a panel this rack never opened: the bytes kept for it are
    /// yesterday's picture, so every instance is asked what it is now, on the
    /// beat the news arrived, and the next save carries that instead. An
    /// announcement is followed once: a refusal is remembered as said, and the
    /// same words are not refused again every quarter second — the rack waits
    /// for the rack inside it to say something different.
    fn follow_the_racks_inside(&mut self) {
        const EVERY: Duration = Duration::from_millis(250);
        if self.asked.is_some_and(|last| last.elapsed() < EVERY) || self.busy() {
            return;
        }
        self.asked = Some(Instant::now());
        // Ask first, act after: following an announcement builds the very session
        // the questions were asked of, and a borrow that has to outlive its own
        // answer is a borrow that cannot.
        let mut announcements = Vec::new();
        let mut recaptured = None;
        {
            let Some(session) = self.session.as_mut() else {
                return;
            };
            for card in self.cards.iter() {
                if card.binding.class != crate::CLASS_ID {
                    continue;
                }
                let (Some(input), Some(output), Some(revision)) = (
                    session.parameter(card.id, crate::PUBLISHED_IN_WIDTH),
                    session.parameter(card.id, crate::PUBLISHED_OUT_WIDTH),
                    session.parameter(card.id, crate::PUBLISHED_REVISION),
                ) else {
                    continue;
                };
                let heard = self.said.insert(card.id, (input, output, revision));
                if heard.is_some_and(|(_, _, last)| last != revision)
                    && let Ok(states) = session.save_states()
                {
                    recaptured = Some(states);
                }
                let (Some(input), Some(output)) = (published(input), published(output)) else {
                    continue;
                };
                if card.inputs.count() == input.count() && card.outputs.count() == output.count() {
                    continue;
                }
                // These very words have been heard before: followed, or refused
                // and said out loud. A nested rack that cannot be wired where its
                // operator wants it has been answered; asking the plan again a
                // quarter second later would move the refusal no further than
                // asking it twice moves a wall.
                if heard.is_some_and(|(last_in, last_out, _)| {
                    published(last_in) == Some(input) && published(last_out) == Some(output)
                }) {
                    continue;
                }
                announcements.push((card.id, input, output));
            }
        }
        if let Some(states) = recaptured {
            self.states.extend(states);
            self.persist();
        }
        if announcements.is_empty() {
            return;
        }
        let mut cards = self.cards.clone();
        let mut said = String::new();
        for (id, input, output) in announcements {
            let Some(card) = cards.iter_mut().find(|card| card.id == id) else {
                continue;
            };
            let name = card.name.clone();
            let (worn_in, worn_out) = card.take_pair(input, output);
            if !said.is_empty() {
                said.push_str("; ");
            }
            said.push_str(&format!(
                "{name} says it is {worn_in} in and {worn_out} out"
            ));
        }
        match seat(cards, self.route()) {
            Ok((seated, folds)) => {
                let folded = folded(&seated, &folds);
                if !folded.is_empty() {
                    said = format!("{said}; {folded}");
                }
                if self.edit(seated) {
                    self.message = said;
                }
            }
            Err(error) => self.message = format!("{said} — {error}"),
        }
    }
    /// Restore records through the same trusted entry loader used for file drops.
    pub(crate) fn restore(&mut self, cards: Vec<Card>, states: BTreeMap<NodeId, Vec<u8>>) {
        self.states = states;
        if let Some(action) = &mut self.action {
            action.cards = cards;
        }
    }
    pub(crate) fn paused(&self, id: u64) -> bool {
        self.paused.contains(&id)
    }
    pub(crate) fn set_paused(&mut self, id: u64, paused: bool) {
        if paused {
            self.paused.insert(id);
        } else {
            self.paused.remove(&id);
        }
        self.wires.set_paused(NodeId(id), paused);
    }
    pub(crate) fn bypassed(&self, id: u64) -> bool {
        self.bypassed.contains(&id)
    }
    pub(crate) fn set_bypassed(&mut self, id: u64, bypassed: bool) {
        if bypassed {
            self.bypassed.insert(id);
        } else {
            self.bypassed.remove(&id);
        }
        self.wires.set_bypassed(NodeId(id), bypassed);
    }
    /// Aim the ward at `card` and start `program`, at the rate the running
    /// chain was built at. Refused, with a reason the panel can say: the
    /// lens measures a live chain and no other, and it measures a card the
    /// rack actually holds.
    pub fn surg_arm(&self, card: NodeId, program: crate::surg::Program) -> Result<(), String> {
        if self.live_rate == 0.0 {
            return Err("the ward measures a running chain: open a transport first".into());
        }
        if !self.cards.iter().any(|held| held.id == card) {
            return Err("that card is not in the rack any more".into());
        }
        self.surg.arm(card, program, self.live_rate)
    }
    /// Lower the lens. A finished program lowered itself; this is the
    /// operator's way out of one still reading, and the panel's way of
    /// letting go of a card that left the rack mid-sweep.
    pub fn surg_disarm(&self) {
        self.surg.disarm();
    }
    /// What the rack remembers for one wire, in dB: the trim a resumed rack
    /// opens its meter at, and what gets saved back out. `None` means the rack
    /// holds no record of this wire at all, which is what a card dragged in
    /// this session looks like before its first trim.
    pub(crate) fn trim(&self, id: u64, side: bool) -> Option<f32> {
        self.trims.get(&(id, side)).copied()
    }
    /// Take ownership of a wire's trim — and write it where the sound is made.
    /// Every way a trim moves goes through here: a drag, a click, a typed
    /// number, a value arriving from a saved file or from an undo, and
    /// [`Runtime::persist_document`] needs to know nothing about which one it
    /// was. A non-finite number is refused rather than remembered: the engine
    /// already declines to apply one, and a `NaN` written into the settings file
    /// would come back as a file the rack cannot read.
    pub(crate) fn set_trim(&mut self, id: u64, side: bool, gain_db: f32) {
        if !gain_db.is_finite() {
            return;
        }
        let gain_db = gain_db.clamp(-crate::TRIM_DB, crate::TRIM_DB);
        self.trims.insert((id, side), gain_db);
        // The engine's slot rides with the number, the way a pause's and a
        // bypass's do: the drag is audible on the frame it happens, and a chain
        // built later picks the same number up from [`Runtime::restate_wires`].
        if let Some(key) = wire_slot_key(id, side) {
            self.wires.set_gain(key, linear_gain(gain_db));
        }
    }
    /// Whether the rack remembers this wire as an open circuit. `false` means it
    /// holds no break here, which is what every wire of a card dragged in this
    /// session looks like: a cable is closed until somebody throws its switch.
    pub(crate) fn open_circuit(&self, id: u64, side: bool) -> bool {
        self.open_circuits.contains(&(id, side))
    }
    /// Take ownership of a wire's break, for the same reason
    /// [`Runtime::set_trim`] takes ownership of a trim: the right-click that
    /// throws the switch is one of several ways it moves — a saved file and an
    /// undo are others — and [`Runtime::persist_document`] should not have to care which
    /// one moved it. Closing a wire takes its entry out again rather than
    /// recording a `false`, so the set stays a list of the cables actually
    /// broken and a rack with nothing broken saves out as one. The engine's slot
    /// rides with it, as [`Runtime::set_trim`]'s does.
    pub(crate) fn set_open_circuit(&mut self, id: u64, side: bool, open: bool) {
        if open {
            self.open_circuits.insert((id, side));
        } else {
            self.open_circuits.remove(&(id, side));
        }
        if let Some(key) = wire_slot_key(id, side) {
            self.wires.set_open(key, open);
        }
    }
    /// Whether the meter on this terminal performs its inversion. `false`
    /// means it passes the wire as written, which is what every terminal of a
    /// card dragged in this session looks like, and every terminal of a file
    /// that does not name the operation.
    pub(crate) fn inverted(&self, id: u64, side: bool) -> bool {
        self.inversions.contains(&(id, side))
    }
    /// Take or release the inversion a meter performs on its terminal, for
    /// the same reasons [`Runtime::set_open_circuit`] takes a break: the
    /// right-click is one of several ways the state moves, the engine's slot
    /// rides with it so the change is audible on the frame it happens, and a
    /// chain built later restates it from here.
    pub(crate) fn set_polarity(&mut self, id: u64, side: bool, inverted: bool) {
        if inverted {
            self.inversions.insert((id, side));
        } else {
            self.inversions.remove(&(id, side));
        }
        if let Some(key) = wire_slot_key(id, side) {
            self.wires.set_polarity(key, inverted);
        }
    }
    /// Whether the meter on this terminal runs hot: it keeps its column and
    /// reads −48…[`crate::TRIM_DB`] dBFS in it, holding its red report line
    /// at that ceiling.
    /// `false` means the plain law — over full scale is a report, held
    /// until clicked. This is a reading decision the meter makes, not a
    /// number the signal carries, so unlike [`Runtime::set_polarity`] it
    /// asks nothing of the engine's slot: the wire is the same either way,
    /// and the GUI's peak-hold is the only reader to change its law.
    pub(crate) fn hot(&self, id: u64, side: bool) -> bool {
        self.hot_meters.contains(&(id, side))
    }
    /// Take or release the hot mode of one meter, for the reason the trims
    /// and the switches are held here rather than in the GUI: the rack is
    /// the mode's only truth, it saves what it holds, and a meter built
    /// later — after a rebuild, after a close, behind a stub nobody has
    /// clicked — has to be born reading the way its operator left it.
    pub(crate) fn set_hot_mode(&mut self, id: u64, side: bool, hot: bool) {
        if hot {
            self.hot_meters.insert((id, side));
        } else {
            self.hot_meters.remove(&(id, side));
        }
    }
    /// Re-state the rack's whole gain staging on the engine's wire table: every
    /// trim it holds and every cable it holds out, at the keys they are
    /// registered under.
    ///
    /// The table comes back reset with each new chain — [`LiveAudio::attach_wire_levels`]
    /// hands over a fresh set of slots, which is why a trim set while audio was
    /// stopped used to need saying again — so this belongs at the build, beside
    /// the bypasses and pauses that are restated there for the same reason. And
    /// it belongs to the rack rather than to a window re-claiming its meters
    /// every frame: a rack inside a host has no window, and the same ears.
    ///
    /// The rack's own two jacks ride the same table as its cards — the capture
    /// node's output side carries the IN jack's trim, the master slot the OUT
    /// jack's — so a rack that was saved with the input down and a cable out
    /// comes back sounding saved, whoever asked for the chain.
    fn restate_wires(&self, cards: &[Card]) {
        for (id, side) in cards
            .iter()
            .flat_map(|card| [(card.id.0, false), (card.id.0, true)])
            .chain([(0, true), (MASTER_WIRE_KEY, false)])
        {
            let Some(key) = wire_slot_key(id, side) else {
                continue;
            };
            // A wire the rack holds no number for is a wire at unity, which is
            // what its slot was born at; a break and a polarity are bools, so
            // they are always worth saying, and saying `false` to a closed,
            // as-written cable is the truth.
            if let Some(db) = self.trim(id, side) {
                self.wires.set_gain(key, linear_gain(db));
            }
            self.wires.set_open(key, self.open_circuit(id, side));
            self.wires.set_polarity(key, self.inverted(id, side));
        }
    }
    /// The level a minimised meter has to reach to be drawn in colour, in dB.
    /// The view reads this every frame it paints a stub box, so it lives here
    /// rather than being read out of the settings file over and over.
    pub(crate) fn meter_gate(&self) -> f32 {
        self.meter_gate_db
    }
    /// Take ownership of the meter gate, for the same reason [`Runtime::set_trim`]
    /// takes ownership of a trim: the settings page is one of several ways the
    /// number can move, and [`Runtime::persist_document`] should not have to care which
    /// one moved it. A non-finite number is refused; the gate stays where it
    /// was, and the next save writes the value the rack is actually using.
    pub(crate) fn set_meter_gate(&mut self, db: f32) {
        if db.is_finite() {
            self.meter_gate_db = db;
        }
    }
    /// Ask for the widths of the rack's two ends and have the chain rewired for them.
    ///
    /// A question only a rack whose caller is a host is asked, and only of the
    /// settings page: a rack that opens devices takes both ends from the machine it
    /// was pointed at — one capture channel is a fact about a device, and the
    /// playback width is how many channels the chosen route carries — and
    /// [`Route::of_hosted`] is where the two fields are read at all. A page for a
    /// rack with a device therefore shows neither row: it would offer back a choice
    /// the machine has already made and the wires have already answered for.
    ///
    /// The ask goes through the same door every settings change goes through, with
    /// only the two widths moved, and that door is why nothing here knows how to
    /// rebuild a chain: it stops what is running, refuses an arrangement the wires
    /// cannot honour — a card that has been fed a mono wire does not become stereo
    /// because the rack's `IN` jack widened — and keeps the configuration the rack
    /// was running when it refused. So the ends an operator asked for are never left
    /// written down beside a chain that is not walking them, which is the one way
    /// this rack could have drawn wires its audio was not making. `message` carries
    /// which way it went, for the caption and for a hosted rack's own line.
    pub(crate) fn set_ends(
        &mut self,
        input: Option<crate::Width>,
        output: Option<crate::Width>,
    ) -> Result<(), String> {
        let mut settings = self.applied.clone();
        settings.preferences.input_width = input;
        settings.preferences.output_width = output;
        if settings.preferences.input_width == self.applied.preferences.input_width
            && settings.preferences.output_width == self.applied.preferences.output_width
        {
            // The ends the rack already has. A page's row can be picked without
            // being changed, and a rack that stopped its chain to be told what it
            // already knew would make a click on a row cost a gap in the audio.
            return Ok(());
        }
        self.apply(settings).map(|_| ())
    }
    pub(crate) fn persist(&mut self) {
        if self.action.is_some() || self.opening.is_some() {
            return;
        }
        // With neither door open there is nothing this could accomplish, and the
        // capture below is not free: it walks every card and asks the plugins that
        // reported a change to write their bytes out.
        if self.persistence_path.is_none() && self.host.is_none() {
            return;
        }
        if self.persistence_path.is_some() {
            self.persistence.attempted();
        }
        if let Some(session) = &mut self.session {
            // New instances start dirty; subsequent capture is driven by
            // state/parameter notifications, never by elapsed time alone.
            match session.save_changed_states() {
                Ok(states) => self.states.extend(states),
                Err(error) => {
                    self.message = error;
                    return;
                }
            }
        }
        self.persist_document();
    }
    /// Geometry, routing and rack controls save cached plugin bytes, without
    /// entering unrelated plugin state callbacks from window-event handling.
    /// The document leaves the rack, by whichever door its holder opened.
    ///
    /// A rack with a record writes it, and a rack whose caller is a host hands the
    /// same picture to [`Runtime::host`] — which is how an edit made on a panel inside
    /// a DAW reaches the session that gets saved. One call to `document_preferences`
    /// feeds both, because a rack that wrote one and not the other would hold two
    /// pictures of itself, and the file is the one an operator would trust.
    ///
    /// The caller's door is a serialization of the same struct the file gets, once per
    /// edit; the standalone's `host` is `None`, so that cost is paid only by a rack
    /// somebody is holding, on the click that asked for it.
    pub(crate) fn persist_document(&mut self) {
        if self.action.is_some() || self.opening.is_some() {
            return;
        }
        if self.persistence_path.is_none() && self.host.is_none() {
            return;
        }
        let preferences = self.document_preferences();
        // The caller first and by reference: the branch below moves the picture into
        // `applied` when the file took it, and a rack that had told its caller about
        // a state the disk refused would have said something that is not true.
        if let Some(host) = &self.host {
            host(&preferences);
        }
        if let Some(path) = self.persistence_path.clone() {
            match self.persistence.save(&path, &preferences) {
                Ok(true) => self.applied.preferences = preferences,
                Ok(false) => {}
                Err(error) => self.message = error,
            }
        }
    }
    /// The rack's whole picture, in the one tongue the preset file, the settings
    /// record, the comparison's memory and a host's state blob all speak. Written
    /// from what the rack holds right now, which is why it lives beside the
    /// memory rather than beside the file: whoever holds a rack — a window, a
    /// host, an outer rack — gets the same words for it, and can hand them back.
    pub(crate) fn document_text(&self) -> String {
        ron::to_string(&self.document_preferences()).unwrap_or_default()
    }
    pub(crate) fn document_preferences(&self) -> crate::RackPreferences {
        // A legacy file with crossing spans can still be saved without
        // inventing a structured interpretation or panicking during autosave.
        let routing = flow(&self.cards).ok();
        let plugins: Vec<_> = self
            .cards
            .iter()
            .enumerate()
            .map(|(index, card)| crate::SavedPlugin {
                routing: if index == 0 { routing.clone() } else { None },
                id: card.id.0,
                stage: card.stage,
                branch: card.branch,
                span: card.span,
                // The width the chain was built around is a fact about
                // this rack, not a fact about the plugin: the plugin may
                // offer several, and the rack remembers the one it aimed
                // the card at.
                width: Some(card.inputs.count() as u8),
                path: card.path.clone(),
                class: card.binding.class.clone(),
                name: card.name.clone(),
                state: self.states.get(&card.id).cloned(),
                editor: self.editor_geometry.get(&card.id).copied(),
                // A card carries its own trims and breaks out of the rack's
                // memory, so a card removed from the canvas takes them with it.
                // The maps themselves keep their entries, exactly as
                // `editor_geometry` does: an edit may be undone, and a trim or a
                // switch the operator set is the kind of thing worth having
                // back.
                gain_in: self.trim(card.id.0, false).unwrap_or_default(),
                gain_out: self.trim(card.id.0, true).unwrap_or_default(),
                open_in: self.open_circuit(card.id.0, false),
                open_out: self.open_circuit(card.id.0, true),
                invert_in: self.inverted(card.id.0, false),
                invert_out: self.inverted(card.id.0, true),
                hot_in: self.hot(card.id.0, false),
                hot_out: self.hot(card.id.0, true),
                bypassed: self.bypassed(card.id.0),
                paused: self.paused(card.id.0),
            })
            .collect();
        crate::RackPreferences {
            plugins,
            meter_gate_db: self.meter_gate_db,
            output_gain_db: self.trim(u64::MAX, false).unwrap_or_default(),
            input_gain_db: self.trim(0, true).unwrap_or_default(),
            output_invert: self.inverted(u64::MAX, false),
            input_invert: self.inverted(0, true),
            output_hot: self.hot(u64::MAX, false),
            input_hot: self.hot(0, true),
            current_preset: self.preset_name.clone(),
            // The two ends travel with the document they were chosen for, which
            // is how a rack that asks for two channels in is still a rack that
            // asks for two channels in when somebody else is holding it.
            input_width: self.applied.preferences.input_width,
            output_width: self.applied.preferences.output_width,
        }
    }
    /// Wear a preset: the same roster door [`Runtime::edit`] walks through —
    /// refused while the engine is busy or the roster cannot be wired — with
    /// one difference the name on `states` makes. The byte-states ride with
    /// the roster rather than being written into the rack's memory first,
    /// because the chain coming down will report what its plugins hold *now*,
    /// and that report must not become the preset's picture; the build takes
    /// `states` as the last word instead, and the instances of the chain
    /// being replaced are not carried forward for this one build. `name` is
    /// what the title bar will read once the chain arrives — the load list's
    /// word for the `Default` row included — and it waits for that arrival
    /// like everything else about the load. Returns whether the rack took
    /// the roster, for the same reason [`Runtime::edit`] answers: a load the
    /// rack refused must not leave its name anywhere.
    pub(crate) fn wear(
        &mut self,
        name: Option<String>,
        cards: Vec<Card>,
        states: BTreeMap<NodeId, Vec<u8>>,
    ) -> bool {
        if self.busy() {
            return false;
        }
        let cards = match flow(&cards).and_then(|root| arrange_flow(cards, root)) {
            Ok(cards) => cards,
            Err(error) => {
                self.message = error;
                return false;
            }
        };
        if let Err(error) = refuse(chain(&cards, self.route()), &cards) {
            self.message = error;
            return false;
        }
        self.preset_states = Some(states);
        self.pending_preset = Some(name);
        self.halted = false;
        self.retries = 0;
        self.begin(Action {
            settings: self.applied.clone(),
            cards,
            reply: None,
            rollback: false,
        });
        true
    }
    /// Wear a whole picture: the roster through [`Runtime::wear`], then every
    /// value in it through the setter that owns it — because a setter is the only
    /// place that knows all of a value's owners: the number the rack remembers,
    /// the engine's slot it lands on, and what a resumed rack comes back wearing.
    ///
    /// This is what a rack does with a document that arrives from outside a
    /// window: a preset's text, a host's state blob, an outer rack's card. A
    /// window watching the load does its own second pass for its mirrors, which
    /// are drawings rather than facts.
    ///
    /// A roster the plugins or the jacks refuse is refused outright, reason in the
    /// message line and rack untouched: a load is never half-worn.
    pub(crate) fn wear_picture(
        &mut self,
        name: Option<String>,
        roster: Roster,
        picture: &crate::RackPreferences,
    ) -> bool {
        let Roster { cards, states } = roster;
        if !self.wear(name, cards, states) {
            if self.busy() {
                self.message =
                    "The rack is between chains — ask the load again when it settles".into();
            }
            return false;
        }
        self.set_meter_gate(picture.meter_gate_db);
        // The rack's own two jacks, keyed the way the rack keys them: the OUT
        // jack under the id no card can ever hold, the IN jack under the capture
        // node's own — and now each one reaches the engine's slot too, which is
        // what [`Runtime::restate_wires`] then carries onto every chain after.
        self.set_trim(MASTER_WIRE_KEY, false, picture.output_gain_db);
        self.set_trim(0, true, picture.input_gain_db);
        self.set_polarity(MASTER_WIRE_KEY, false, picture.output_invert);
        self.set_polarity(0, true, picture.input_invert);
        self.set_hot_mode(MASTER_WIRE_KEY, false, picture.output_hot);
        self.set_hot_mode(0, true, picture.input_hot);
        for saved in &picture.plugins {
            self.set_trim(saved.id, false, saved.gain_in);
            self.set_trim(saved.id, true, saved.gain_out);
            self.set_open_circuit(saved.id, false, saved.open_in);
            self.set_open_circuit(saved.id, true, saved.open_out);
            self.set_polarity(saved.id, false, saved.invert_in);
            self.set_polarity(saved.id, true, saved.invert_out);
            self.set_hot_mode(saved.id, false, saved.hot_in);
            self.set_hot_mode(saved.id, true, saved.hot_out);
            self.set_bypassed(saved.id, saved.bypassed);
            self.set_paused(saved.id, saved.paused);
        }
        true
    }
    /// Ask for the state a refused opening goes back out of. Once something has
    /// been applied there is a state worth going back to, and that is what gets
    /// asked for. Before anything has been applied there is nothing to go back
    /// to but the empty rack [`Runtime::new`] started from — and the rack writes
    /// what it holds into its settings file, so going back to that writes out an
    /// empty rack and a saved chain is gone over a driver that would not open.
    /// So until something has been applied, the chain of the action that failed
    /// is kept and only its devices are dropped: the window keeps what it was
    /// given, and the message says what was refused.
    fn retreat_to(&mut self, asked: &Settings, cards: &[Card]) {
        let (settings, cards) = if self.session.is_some() {
            (self.applied.clone(), self.cards.clone())
        } else {
            (
                Settings {
                    backend: None,
                    ..asked.clone()
                },
                cards.to_vec(),
            )
        };
        self.retreat = Some((settings.clone(), cards.clone()));
        self.begin(Action {
            settings,
            cards,
            reply: None,
            rollback: true,
        });
    }
    fn recover(&mut self, error: String, asked: Option<(&Settings, &[Card])>) {
        self.message = error.clone();
        self.diagnostic = Some(error);
        if self.retries >= 3 {
            self.close_audio_only();
            return;
        }
        self.retries += 1;
        match asked {
            Some((settings, cards)) => self.retreat_to(settings, cards),
            None => {
                let (settings, cards) = self
                    .retreat
                    .clone()
                    .unwrap_or_else(|| (self.applied.clone(), self.cards.clone()));
                self.begin(Action {
                    settings,
                    cards,
                    reply: None,
                    rollback: true,
                });
            }
        }
    }
    fn close_audio_only(&mut self) {
        self.halted = true;
        if let Some(session) = &self.session {
            session.request_stop();
        }
        // Same handback as `closing`: take the chain off the driver's
        // thread here, and let the next tick's service collect what it
        // returns. The session survives this; the streams do not.
        if let Some(handle) = &self.graph {
            drop(handle.reclaim());
            self.graph_running = false;
        }
        if let Some(io) = self.io.take() {
            let idle = self.idle.take();
            let graph = self.graph.take();
            self.live_settings = None;
            std::thread::spawn(move || {
                drop(graph);
                drop(idle);
                drop(io);
            });
        }
        self.levels.input.store(0, Ordering::Relaxed);
        self.levels.output.store(0, Ordering::Relaxed);
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            session.request_stop();
        }
        let pending = retirement::Pending {
            session: self.session.take(),
            retired: self.retired.take(),
            worker: self.worker.take(),
            stopping: self.stopping.take(),
            io: self.io.take(),
            idle: self.idle.take(),
            graph: self.graph.take(),
        };
        self.graph_running = false;
        // Drop cannot keep pumping an event loop. Retain native ownership on
        // this thread and let subsequent UI ticks collect completed workers.
        retirement::defer(pending);
        retirement::poll();
    }
}
/// One block's linear true-peak reading of a stereo pair. Each channel keeps
/// its reconstruction history across blocks, so a crest that straddles a block
/// boundary is still found. A reading above `1.0` is a finding, not an
/// overflow: the waveform between the samples really is over full scale.
fn block_peak(meters: &mut [TruePeak; 2], left: &[f32], right: &[f32]) -> f32 {
    for (channel, meter) in [left, right].into_iter().zip(meters.iter_mut()) {
        meter.process(channel);
    }
    meters[0].take().max(meters[1].take())
}
/// How many frames this lap may hand the chain. Three owners have a say:
/// the device, which has delivered `arrived`; the graph, which was prepared
/// for a block of `BLOCK`; and, on the fixed cushion's road, the clock the
/// two of them share, which allots one device block to each decision. A
/// lap is the unit of work the scheduler can lose, and its cost lands on the
/// callback's deadline, so the tightest of the three is the only bound all
/// three can honour. What the standing queue absorbs, the bound makes
/// frequent: one lost lap then costs one block of surplus or sag on each
/// ring — the exact piece the next single callback already knows how to
/// trim, or already spent.
fn lap_frames(arrived: usize, budget: Option<usize>) -> usize {
    arrived.min(BLOCK).min(budget.unwrap_or(usize::MAX))
}
/// Start the device-independent DSP owner. The matching main-thread session
/// must be serviced and stopped before joining this worker.
pub fn spawn_dsp(
    mut audio: LiveAudio,
    mut io: Endpoints,
    levels: Arc<Levels>,
    route: Route,
) -> JoinHandle<Endpoints> {
    std::thread::spawn(move || {
        // Ask first, before a single sample moves. The graphed road
        // inherits the driver thread's standing; a worker that never asks
        // runs at the same rank as the file indexer, and the whole point
        // of leaving the callback for a cushion is to spend the ring on
        // the marathons rather than on being preempted between them. The
        // answer is discarded on purpose: a thread that could not get
        // real-time priority still carries the chain, at whatever rank it
        // was given, and the ledger's ring row will show what that rank
        // costs.
        let _ = nice_common::audio_io::raise_thread_priority();
        // Name this thread to the transport's bell before the first look
        // at the rings — that order is the arm of the no-missed-signal
        // argument the wake keeps (`Wake::register` in the transport's
        // own file). A rebuilt chain reusing these rings replaces the
        // retired generation's handle with this thread's here, once,
        // before any check a racing bell could fool.
        io.wake.register();
        // The transport carries a two-channel frame each way, which is as
        // wide as any route the settings can describe gets. Feeding the rack
        // fewer channels than that, and reading back only what it has to
        // hand on, is what makes the canvas's `IN`/`OUT` widths the widths
        // the device really moves.
        let feeds = route.input.count().clamp(1, 2);
        let drains = route.output.count().clamp(1, 2);
        let mut left = [0.0; BLOCK];
        let mut right = [0.0; BLOCK];
        let mut out_left = [0.0; BLOCK];
        let mut out_right = [0.0; BLOCK];
        // Both sides keep their reconstruction history from block to block, so
        // a crest that lands across a block boundary is still found.
        let mut meter_in = [TruePeak::new(), TruePeak::new()];
        let mut meter_out = [TruePeak::new(), TruePeak::new()];
        // The transport's own heartbeat, to tell a fill the callback is still
        // renewing from one it published on its way out of the process.
        let mut seen_blocks = io.counters.output.load(Ordering::Acquire);
        loop {
            // The input allowance, honoured from the consuming end: a
            // stalled worker or a replaying provider leaves a backlog no
            // one should faithfully replay, but only what stands past the
            // allowance spills — audio inside it is slack the chain will
            // still hear, the capture side publishes how deep the ring
            // stands, and the listener returns inside the dial's own worst
            // case in one lap. The discards are counted, not suffered.
            io.trim_stale();
            // The same honesty from the full side. On the fixed cushion's
            // road the callback discards whatever stands above the chosen
            // queue, because that audio is already later than the latency
            // the operator counted out — so a lap begun on top of that
            // surplus spends the chain on frames the next callback throws
            // away. The callback ends the state within one block of its own,
            // which is why this waits rather than drains, and why it only
            // believes the reading while the transport's block count moves:
            // a fill published by a transport that has stopped would be a
            // reason to wait forever.
            let blocks = io.counters.output.load(Ordering::Acquire);
            let running = blocks != seen_blocks;
            seen_blocks = blocks;
            if io.overfed(running) {
                // The drain callback's bell ends this wait on the first
                // fill low enough to work against — the sleep is woken
                // by the very callback that lowers the fill it waits
                // for, not by the backstop that only re-asks.
                io.wait_for_wake(Duration::from_micros(250));
                continue;
            }
            // And one lap's work is bounded by the queue that has to absorb
            // it, not by the block size the plugins were sized for: a late
            // lap then costs exactly the cushion, which is the sum the
            // standing queue was counted out to spend on being late. The
            // roads without a fixed cushion — the elastic monitor, whose
            // backlog is its answer to two clocks — keep the wide lap.
            let count = lap_frames(io.input.slots(), io.lap_budget());
            let mut energy = 0.0f64;
            for frame in 0..count {
                let samples = io.input.pop().unwrap();
                left[frame] = samples[0];
                right[frame] = samples[1];
                energy += f64::from(samples[0]).powi(2);
            }
            // A one-channel route has one channel to measure, and the second
            // half of the transport's frame is that same channel duplicated —
            // reading it twice keeps the RMS of the signal rather than
            // averaging it down against silence.
            let (in_left, in_right) = if feeds == 2 {
                (&left[..count], &right[..count])
            } else {
                (&left[..count], &left[..count])
            };
            let input_peak = block_peak(&mut meter_in, in_left, in_right);
            let feed = [&left[..count], &right[..count]];
            let mut group = [&mut out_left[..count], &mut out_right[..count]];
            let status = audio.process(&feed[..feeds], &mut [&mut group[..drains]], count);
            if status == Ok(LiveStatus::Stopped) {
                break;
            }
            if count == 0 {
                // Nothing has arrived. The capture callback rings the
                // moment a block becomes readable — after the push,
                // after the backlog reading, after the block counter —
                // so this sleep ends at the frame that caused it. The
                // half-250-µs mean of the old polling wait, six to
                // twelve frames of uncounted latency at 48 kHz, is gone
                // from the path: the backstop is for a chain stopping
                // mid-sleep, and the `backstops` counter proves that is
                // all it ever is beside a running transport.
                io.wait_for_wake(Duration::from_micros(250));
                continue;
            }
            if status.is_err() {
                continue;
            }
            let mut output_energy = 0.0f64;
            for frame in 0..count {
                output_energy += f64::from(out_left[frame])
                    .powi(2)
                    .max(f64::from(out_right[frame]).powi(2));
                // A mono rack output hands the same value to both hands of
                // the frame: a mono device route takes the first, and the
                // transport's own fold of a two-channel route back to one is
                // `(l + r) * 0.5`, which returns that value untouched.
                let right = if drains == 2 {
                    out_right[frame]
                } else {
                    out_left[frame]
                };
                let _ = io
                    .output
                    .push(nice_common::resample::StereoFrame([out_left[frame], right]));
            }
            let (out_left_meter, out_right_meter) = if drains == 2 {
                (&out_left[..count], &out_right[..count])
            } else {
                (&out_left[..count], &out_left[..count])
            };
            let output_peak = block_peak(&mut meter_out, out_left_meter, out_right_meter);
            levels
                .input_peak
                .store(input_peak.to_bits(), Ordering::Relaxed);
            levels
                .output_peak
                .store(output_peak.to_bits(), Ordering::Relaxed);
            levels.updated.store(crate::now_ms(), Ordering::Release);
            levels.input.store(
                ((energy / count as f64).sqrt() as f32).to_bits(),
                Ordering::Relaxed,
            );
            levels.output.store(
                ((output_energy / count as f64).sqrt() as f32).to_bits(),
                Ordering::Relaxed,
            );
        }
        levels.input.store(0, Ordering::Relaxed);
        levels.output.store(0, Ordering::Relaxed);
        io
    })
}
/// The graphed transport's chain: the body of [`spawn_dsp`]'s loop moved
/// into the device callback itself. The metering is the worker's metering,
/// the levels are the worker's levels, and the answer to a requested stop
/// is the same "come down" — only said to the driver between blocks rather
/// than to a thread between polls, which is the whole of the difference.
///
/// This runs on the driver's thread at the driver's priority, which is
/// what a CLAP `process` already promises of its caller; nothing in here
/// allocates, waits or wakes. The one lock, taken by the chain slot inside
/// the transport's [`Pull`](nice_common::audio_io::Pull), is held only
/// here, and only ever contended by a rack between blocks.
struct GraphedDsp {
    audio: LiveAudio,
    levels: Arc<Levels>,
    feeds: usize,
    drains: usize,
    meter_in: [TruePeak; 2],
    meter_out: [TruePeak; 2],
}
impl GraphedDsp {
    fn new(audio: LiveAudio, levels: Arc<Levels>, route: Route) -> Self {
        // The same widths `spawn_dsp` reads from the route: the transport
        // carries two channels each way whatever the route picks, and the
        // rack is fed and drained only as wide as the device moves.
        let feeds = route.input.count().clamp(1, 2);
        let drains = route.output.count().clamp(1, 2);
        Self {
            audio,
            levels,
            feeds,
            drains,
            meter_in: [TruePeak::new(), TruePeak::new()],
            meter_out: [TruePeak::new(), TruePeak::new()],
        }
    }
}
impl Graph for GraphedDsp {
    fn process(
        &mut self,
        left: &[f32],
        right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) -> bool {
        let count = left.len();
        let mut energy = 0.0f64;
        for sample in left {
            energy += f64::from(*sample).powi(2);
        }
        // The one-channel route's mirrored second half, exactly as
        // `spawn_dsp` reads it: the RMS stays the signal's, not averaged
        // down against a channel the device never carries.
        let (in_left, in_right) = if self.feeds == 2 {
            (left, right)
        } else {
            (left, left)
        };
        let input_peak = block_peak(&mut self.meter_in, in_left, in_right);
        let feed = [in_left, in_right];
        // Scoped reborrow: the group hands the two output slices to the
        // engine for exactly one call, and the metering below reads them
        // back as soon as the engine is done with them.
        let status = {
            let mut group: [&mut [f32]; 2] = [&mut out_left[..], &mut out_right[..]];
            self.audio
                .process(&feed[..self.feeds], &mut [&mut group[..self.drains]], count)
        };
        if status == Ok(LiveStatus::Stopped) {
            // The chain was asked to stop: the transport keeps cycling
            // silence, and the rack's next tick takes the pieces back.
            return false;
        }
        // A mono rack output hands the same value to both hands of the
        // frame, so the transports' mono fold — `(l + r) * 0.5` — returns
        // the graph's left untouched, whichever backend routes it.
        if self.drains == 1 {
            out_right[..count].copy_from_slice(&out_left[..count]);
        }
        let mut output_energy = 0.0f64;
        for frame in 0..count {
            output_energy += f64::from(out_left[frame])
                .powi(2)
                .max(f64::from(out_right[frame]).powi(2));
        }
        let (out_left_meter, out_right_meter) = if self.drains == 2 {
            (&out_left[..count], &out_right[..count])
        } else {
            (&out_left[..count], &out_left[..count])
        };
        let output_peak = block_peak(&mut self.meter_out, out_left_meter, out_right_meter);
        self.levels
            .input_peak
            .store(input_peak.to_bits(), Ordering::Relaxed);
        self.levels
            .output_peak
            .store(output_peak.to_bits(), Ordering::Relaxed);
        self.levels
            .updated
            .store(crate::now_ms(), Ordering::Release);
        self.levels.input.store(
            ((energy / count.max(1) as f64).sqrt() as f32).to_bits(),
            Ordering::Relaxed,
        );
        self.levels.output.store(
            ((output_energy / count.max(1) as f64).sqrt() as f32).to_bits(),
            Ordering::Relaxed,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::audio::INPUT_WIRE_KEY;
    fn endpoints() -> (
        Endpoints,
        rtrb::Producer<[f32; 2]>,
        rtrb::Consumer<nice_common::resample::StereoFrame>,
    ) {
        let (capture, input) = rtrb::RingBuffer::new(64);
        let (output, consumer) = rtrb::RingBuffer::new(64);
        (
            Endpoints {
                input,
                output,
                counters: Default::default(),
                wake: Default::default(),
                // A test queue this small earns no freshness policy at
                // all, and no fixed cushion: the wide lap is what these
                // legs drove before the cushion road grew a bound.
                stale_limit: usize::MAX,
                stale_keep: 0,
                cushion: None,
            },
            capture,
            consumer,
        )
    }
    /// The three owners of one lap's size, and the smallest of them winning.
    /// The cushion road is the one this binds: its promise is a queue of a
    /// depth the operator counted out in milliseconds, and a catch-up lap
    /// sized for the plugin's arithmetic instead could carry more audio than
    /// that queue can absorb — lateness the dial never admitted to, and a
    /// crack the operator has no way to predict.
    #[test]
    fn a_lap_carries_no_more_than_the_tightest_of_its_three_owners() {
        // A 64-frame device with two blocks standing as cushion.
        assert_eq!(lap_frames(64, Some(128)), 64, "what arrived is due");
        assert_eq!(
            lap_frames(512, Some(128)),
            128,
            "a stall's backlog is bled a cushion at a time, not a block at a time"
        );
        assert_eq!(
            lap_frames(4096, Some(2048)),
            BLOCK,
            "a cushion wider than the graph's block cannot widen the block"
        );
        assert_eq!(
            lap_frames(4096, None),
            BLOCK,
            "the elastic road keeps its wide lap: a deep backlog is its answer to two clocks, not an accident of one"
        );
        assert_eq!(lap_frames(0, Some(128)), 0, "nothing has arrived");
    }
    #[test]
    fn an_expression_seats_its_cards_in_signal_order() {
        // A saved file states its rack twice — as the card list with its
        // stage keys, and as the expression — and a file repaired outside
        // the rack once held the two as a contradiction: the expression said
        // Gate, Eq, Echo, Tuner, Dist, NAM while the list still walked the
        // Tuner before the Echo. The seats are the reconciler's reading of
        // the expression, the order every walk of the rack runs on after
        // load; the Tuner seating after the Echo is the whole of a clip on
        // Echo's output reaching the Tuner's stub when the operator clicks.
        use crate::layout::Flow;
        let root = Flow::series(
            [19u64, 25, 11, 21, 17, 3]
                .into_iter()
                .map(Flow::plugin)
                .collect(),
        );
        let seats = flow_seats(&root).unwrap();
        assert_eq!(
            seats.iter().map(|seat| seat.0).collect::<Vec<_>>(),
            [19u64, 25, 11, 21, 17, 3].map(NodeId).to_vec(),
            "the list walks the signal, not the order a file happened to be written in"
        );
        for (id, stage, branch, span) in &seats {
            assert_eq!(
                (*stage, *branch, *span),
                (id.0, None, None),
                "a card alone in its stage keys the stage, wears no branch and spans it whole"
            );
        }
        // And a shape with a real fork: the parallel pair chains its head's
        // branch onto the stage the head keys, the lone cards beside it keep
        // their own stage, and the walk reads branch before join.
        let forked = Flow::series(vec![
            Flow::plugin(1),
            Flow::parallel(vec![
                Flow::series(vec![Flow::plugin(2), Flow::plugin(3)]),
                Flow::plugin(4),
            ]),
            Flow::plugin(5),
        ]);
        let seats = flow_seats(&forked).unwrap();
        assert_eq!(
            seats,
            vec![
                (NodeId(1), 1, None, None),
                (NodeId(2), 2, Some(2), None),
                (NodeId(3), 2, Some(2), None),
                (NodeId(4), 2, None, None),
                (NodeId(5), 5, None, None),
            ],
            "the forked lane chains its head, and every card sits where the signal passes it"
        );
    }
    #[test]
    fn dropping_a_runtime_does_not_wait_for_a_stalled_dsp_worker() {
        let (release, wait) = std::sync::mpsc::channel();
        let (reported, done) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            let (io, _capture, _playback) = endpoints();
            let mut runtime = Runtime::new(Settings::default());
            runtime.worker = Some(std::thread::spawn(move || {
                wait.recv().unwrap();
                io
            }));
            drop(runtime);
            reported.send(()).unwrap();
            // The stalled worker is retained on the owning thread until it
            // finishes; collect it here rather than relying on TLS shutdown.
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                retirement::poll();
                if retirement::empty() {
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
        });
        let responsive = done.recv_timeout(Duration::from_secs(2)).is_ok();
        release.send(()).unwrap();
        owner.join().unwrap();
        assert!(responsive, "Runtime::drop waited for the DSP worker");
    }
    #[test]
    fn a_worn_preset_waits_for_its_chain_before_it_renames_the_rack() {
        let mut runtime = Runtime::new(Settings::default());
        runtime.action = None;
        // The default picture: an empty roster, no byte-states. Even this
        // may not rename the rack until the chain it asked for arrives — a
        // load the audio refuses is a load that did not happen, and the
        // title bar has no way of knowing which one is coming.
        assert!(runtime.wear(Some("warm".into()), Vec::new(), BTreeMap::new()));
        assert!(runtime.action.is_some(), "the roster went through the door");
        assert_eq!(
            runtime.preset_name, None,
            "a load still on its way has no name yet"
        );
        assert_eq!(runtime.pending_preset, Some(Some("warm".into())));
        assert_eq!(runtime.preset_states, Some(BTreeMap::new()));
        // And while a load is on its way, a second is refused as busy like
        // any roster edit is — and must not leave its name queued behind
        // the first, or the arriving chain would rename the rack to what
        // the operator asked for last rather than the one the chain is for.
        assert!(!runtime.wear(Some("cold".into()), Vec::new(), BTreeMap::new()));
        assert_eq!(
            runtime.pending_preset,
            Some(Some("warm".into())),
            "the refused load took nothing with it"
        );
        assert_eq!(runtime.preset_states, Some(BTreeMap::new()));
    }
    #[test]
    fn audio_off_retirement_keeps_configuration_busy_and_prevents_early_close() {
        let (release, wait) = std::sync::mpsc::channel();
        let mut runtime = Runtime::new(Settings::default());
        runtime.action = None;
        runtime.stopping = Some(std::thread::spawn(move || {
            wait.recv().unwrap();
        }));
        assert!(runtime.busy());
        assert!(!runtime.stopped());
        assert!(runtime.apply(Settings::default()).is_err());
        runtime.close();
        runtime.tick();
        assert!(!runtime.stopped());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    /// A route wide at both ends: the convention the rack carried before the
    /// device was ever asked, and the shape the DSP tests feed it.
    fn wide() -> Route {
        Route {
            input: Channels::Stereo,
            input_rate: None,
            output: Channels::Stereo,
            output_rate: None,
        }
    }
    /// A stage written the way the rack was drawn before lanes carried
    /// spans of their own: every lane full width from the left edge.
    fn lanes(chains: Vec<Vec<(NodeId, Channels, Channels)>>) -> StagePlan {
        chains
            .into_iter()
            .map(|chain| crate::layout::Lane::from(0, chain))
            .collect()
    }
    /// The plan's width arithmetic, witnessed without any plugin: a map is
    /// born only where the rack is allowed to convert — its own two jacks and
    /// the head of a branch — so a pair of mono cards on a mono input costs
    /// exactly one box, the join on the way out to a stereo playback side.
    #[test]
    fn a_plan_carries_its_route_and_maps_only_the_devices_own_ends() {
        let mono = Channels::Mono;
        let graph = plan(
            &[lanes(vec![vec![
                (NodeId(2), mono, mono),
                (NodeId(3), mono, mono),
            ]])],
            Route::default(),
        )
        .expect("mono cards on a mono input");
        let tail = NodeId(u64::MAX - 1);
        assert_eq!(
            graph
                .connections
                .iter()
                .map(|c| (c.from, c.to))
                .collect::<Vec<_>>(),
            vec![
                (NodeId(0), NodeId(2)),
                (NodeId(2), NodeId(3)),
                (NodeId(3), tail),
                (tail, NodeId(u64::MAX)),
            ],
            "the two cards share one bare wire and the head needs no box"
        );
        assert_eq!(graph.nodes[&NodeId(0)], NodeKind::Input(mono));
        assert_eq!(
            graph.nodes[&NodeId(u64::MAX)],
            NodeKind::Output(Channels::Stereo)
        );
        assert_eq!(
            graph.nodes[&tail],
            NodeKind::ChannelMap {
                inputs: mono,
                outputs: Channels::Stereo,
            }
        );
        graph.compile().expect("the mono chain is a legal graph");
    }
    /// The picture on the canvas with nothing in the middle of it: one
    /// capture channel, a stereo playback side, so one circle doing 1 in /
    /// 2 out between the two cards.
    #[test]
    fn an_empty_rack_still_meets_the_playback_width() {
        let (graph, _) = chain(&[], Route::default()).expect("an empty rack still wires");
        let split = NodeId(u64::MAX - 1);
        assert_eq!(
            graph
                .connections
                .iter()
                .map(|c| (c.from, c.to))
                .collect::<Vec<_>>(),
            vec![(NodeId(0), split), (split, NodeId(u64::MAX))]
        );
        assert_eq!(
            junctions(&graph),
            vec![Junction {
                id: split,
                inputs: Channels::Mono,
                outputs: Channels::Stereo,
                from: None,
                to: None,
            }]
        );
        graph.compile().expect("the split is a legal graph");
    }
    #[test]
    fn a_card_alone_in_the_rack_is_seated_as_the_whole_chain() {
        // The empty rack's one drop aims at a rack end, and there is no other
        // card to be placed against: the plugin becomes the chain. The ends
        // are the same seat seen from either side, so nothing about the
        // target it came from survives into the routing.
        assert_eq!(
            solo_seat([NodeId(1)].into_iter(), NodeId(1)),
            Some(crate::layout::Flow::plugin(1))
        );
        // Anything else — no cards, more than one, or a card that is not the
        // one being moved — is placed against what the rack already holds.
        assert_eq!(solo_seat(std::iter::empty::<NodeId>(), NodeId(1)), None);
        assert_eq!(
            solo_seat([NodeId(1), NodeId(3)].into_iter(), NodeId(1)),
            None
        );
        assert_eq!(solo_seat([NodeId(3)].into_iter(), NodeId(1)), None);
    }
    /// Both ends narrow: the rack has nothing to say about width at all, and
    /// the input card hands its one channel straight to the output card.
    #[test]
    fn a_narrow_device_needs_no_box_at_all() {
        let route = Route {
            output: Channels::Mono,
            ..Route::default()
        };
        let (graph, _) = chain(&[], route).expect("a mono rack wires itself");
        assert_eq!(graph.connections.len(), 1);
        assert!(junctions(&graph).is_empty(), "no transition, no circle");
        graph
            .compile()
            .expect("the mono pass-through is a legal graph");
    }
    /// Branches that disagree on width meet at the widest tail: the mono
    /// lane climbs back to stereo on a riser of its own, the stereo lane —
    /// which split off the mono trunk at its own head — joins the mixer
    /// bare-handed, and the mixer is stereo so the trunk needs nothing more
    /// on the way to a stereo output.
    #[test]
    fn a_plan_lifts_each_branch_to_the_widest_tail_before_the_mixer() {
        let mono = Channels::Mono;
        let graph = plan(
            &[lanes(vec![
                vec![(NodeId(2), mono, mono)],
                vec![(NodeId(3), Channels::Stereo, Channels::Stereo)],
            ])],
            Route::default(),
        )
        .expect("a split stage converts at each branch head");
        let riser = graph
            .nodes
            .iter()
            .find(|(_, kind)| {
                matches!(
                    kind,
                    NodeKind::ChannelMap {
                        inputs,
                        outputs,
                    } if *inputs == mono && *outputs == Channels::Stereo
                )
            })
            .map(|(id, _)| *id)
            .expect("the mono branch carries a riser");
        let mixer = graph
            .nodes
            .iter()
            .find(|(_, kind)| matches!(kind, NodeKind::Mixer(_)))
            .map(|(id, _)| *id)
            .expect("the stage mixes");
        assert_eq!(graph.nodes[&mixer], NodeKind::Mixer(Channels::Stereo));
        let feeds = graph
            .connections
            .iter()
            .filter(|c| c.to == mixer)
            .map(|c| c.from)
            .collect::<Vec<_>>();
        assert_eq!(feeds, vec![riser, NodeId(3)]);
        let tail = graph
            .connections
            .iter()
            .find(|c| c.to == NodeId(u64::MAX))
            .unwrap()
            .from;
        assert_eq!(tail, mixer, "a stereo trunk to a stereo output is bare");
        graph.compile().expect("the mixed stage is a legal graph");
    }
    /// Where every branch agrees on mono there is nothing to lift: the mixer
    /// is mono too, and the single map back to stereo waits at the output,
    /// wherever the branches happened to meet.
    #[test]
    fn a_plan_holds_a_unanimous_branch_width_all_the_way_to_the_output() {
        let mono = Channels::Mono;
        let graph = plan(
            &[lanes(vec![
                vec![(NodeId(2), mono, mono)],
                vec![(NodeId(3), mono, mono)],
            ])],
            Route::default(),
        )
        .expect("two mono branches on a mono input");
        let maps = graph
            .nodes
            .values()
            .filter(|kind| matches!(kind, NodeKind::ChannelMap { .. }))
            .count();
        assert_eq!(maps, 1, "only the rack's own output jack converts");
        let mixer = graph
            .nodes
            .iter()
            .find(|(_, kind)| matches!(kind, NodeKind::Mixer(_)))
            .map(|(id, _)| *id)
            .expect("the stage mixes");
        assert_eq!(graph.nodes[&mixer], NodeKind::Mixer(mono));
        let last_map = graph
            .connections
            .iter()
            .find(|c| c.to == NodeId(u64::MAX))
            .unwrap()
            .from;
        assert_eq!(
            graph.nodes[&last_map],
            NodeKind::ChannelMap {
                inputs: mono,
                outputs: Channels::Stereo,
            }
        );
        graph.compile().expect("the mono stage is a legal graph");
    }
    /// A rack of stereo cards on a stereo device still carries no maps at
    /// all — the counts only ever meet as equals.
    #[test]
    fn a_plan_needs_no_crook_when_the_counts_already_agree() {
        let stereo = Channels::Stereo;
        let graph = plan(&[lanes(vec![vec![(NodeId(2), stereo, stereo)]])], wide()).unwrap();
        assert_eq!(graph.connections.len(), 2);
        assert!(
            graph
                .nodes
                .values()
                .all(|kind| !matches!(kind, NodeKind::ChannelMap { .. }))
        );
        graph.compile().expect("the stereo chain is a legal graph");
    }
    /// The shape of the one mono-input bundle this repo ships: it takes the
    /// capture's single channel and answers with two. On a stereo playback
    /// side that is the whole route met at both ends, so the card stands
    /// alone between the cards with no circle anywhere. Put it on a mono
    /// playback side and the rack still runs its mono in — only the way out
    /// is joined, and the join names the card it reads.
    #[test]
    fn a_card_wide_at_one_end_only_meets_the_route_it_was_given() {
        let mono = Channels::Mono;
        let stereo = Channels::Stereo;
        let wide_out = &[lanes(vec![vec![(NodeId(2), mono, stereo)]])][..];
        let graph = plan(wide_out, Route::default()).expect("the card meets both ends");
        assert!(
            junctions(&graph).is_empty(),
            "a mono input and a stereo output are already what the card wants"
        );
        assert_eq!(
            graph
                .connections
                .iter()
                .map(|c| (c.from, c.to))
                .collect::<Vec<_>>(),
            vec![(NodeId(0), NodeId(2)), (NodeId(2), NodeId(u64::MAX))],
            "both of its wires are bare"
        );
        graph.compile().expect("the wide card is a legal graph");

        let narrow = Route {
            output: mono,
            ..Route::default()
        };
        let graph = plan(wide_out, narrow).expect("a narrow playback still takes the card");
        assert_eq!(
            junctions(&graph),
            vec![Junction {
                id: NodeId(u64::MAX - 1),
                inputs: stereo,
                outputs: mono,
                from: Some(NodeId(2)),
                to: None,
            }],
            "the join sits behind the card, on the way to the output card"
        );
        graph.compile().expect("the joined card is a legal graph");
    }
    /// Between two cards the wire is one conductor with nothing in the middle
    /// of it, so a card that wants another width there is refused and named
    /// rather than quietly fed through a map. This is the drop the canvas has
    /// to answer with a reason: a mono card to the right of a stereo one, and
    /// a stereo card to the right of a mono one.
    #[test]
    fn a_card_on_the_wrong_wire_is_refused_not_mapped() {
        let mono = Channels::Mono;
        let stereo = Channels::Stereo;
        let refused = plan(
            &[lanes(vec![vec![
                (NodeId(2), stereo, stereo),
                (NodeId(3), mono, stereo),
            ]])],
            wide(),
        )
        .expect_err("a mono card cannot sit on the stereo wire");
        assert_eq!(
            refused,
            WidthConflict {
                card: NodeId(3),
                wire: stereo,
                wants: mono,
            }
        );
        assert_eq!(
            refused.message(Some("Nice NAM")),
            "Nice NAM needs a mono input — the wire feeding it is stereo"
        );
        assert_eq!(
            refused.message(None),
            "This card needs a mono input — the wire feeding it is stereo"
        );
        let refused = plan(
            &[lanes(vec![vec![
                (NodeId(2), mono, mono),
                (NodeId(3), stereo, stereo),
            ]])],
            wide(),
        )
        .expect_err("nor a stereo card on the wire a mono card leaves");
        assert_eq!(
            refused,
            WidthConflict {
                card: NodeId(3),
                wire: mono,
                wants: stereo,
            }
        );
    }
    /// The two endpoint cards read one thing: the route the audio side was
    /// actually opened with. A playback with no right port is a mono card
    /// whatever the file's channel list says, and while streams run it is
    /// what they run on that the cards report.
    #[test]
    fn the_cards_read_the_route_the_engine_was_opened_with() {
        let mut runtime = Runtime::new(Settings::default());
        assert_eq!(
            runtime.route(),
            Route::default(),
            "a rack that has opened nothing is wired against the default"
        );
        let jack = Settings {
            backend: Some("jack".into()),
            sample_rate: Some(48000.0),
            output_sample_rate: Some(48000.0),
            ..Settings::default()
        };
        runtime.applied = jack.clone();
        assert_eq!(
            runtime.route(),
            Route {
                input: Channels::Mono,
                input_rate: Some(48000.0),
                output: Channels::Mono,
                output_rate: Some(48000.0),
            },
            "a jack playback naming no right port carries one channel"
        );
        runtime.live_settings = Some(Settings {
            jack_output_right: Some("M Series Pro:playback_AUX1".into()),
            ..jack
        });
        assert_eq!(runtime.route().output, Channels::Stereo);
        runtime.applied = Settings::default();
        assert_eq!(
            runtime.route().output,
            Channels::Stereo,
            "the running streams outrank the last apply"
        );
    }
    /// The canvas draws its circles off the compiled graph, so a split and a
    /// join read back with their widths and their two ends — and nothing at
    /// all where the counts already agreed.
    #[test]
    fn junctions_are_read_back_off_the_compiled_graph() {
        let mono = Channels::Mono;
        let stereo = Channels::Stereo;
        let (graph, _) = chain(&[], Route::default()).unwrap();
        let split = NodeId(u64::MAX - 1);
        assert_eq!(
            junctions(&graph),
            vec![Junction {
                id: split,
                inputs: mono,
                outputs: stereo,
                from: None,
                to: None,
            }],
            "both of a bare rack's ends are the rack's own jacks"
        );
        // A stereo card on a mono playback side is the other way round, and
        // now both circles exist: the split names the card it feeds, the join
        // names the card it reads and no drain.
        let graph = plan(
            &[lanes(vec![vec![(NodeId(2), stereo, stereo)]])],
            Route {
                output: mono,
                ..Route::default()
            },
        )
        .unwrap();
        assert_eq!(
            junctions(&graph),
            vec![
                Junction {
                    id: split,
                    inputs: mono,
                    outputs: stereo,
                    from: None,
                    to: Some(NodeId(2)),
                },
                Junction {
                    id: NodeId(u64::MAX - 2),
                    inputs: stereo,
                    outputs: mono,
                    from: Some(NodeId(2)),
                    to: None,
                },
            ],
            "the circles come back in the order the rack is read"
        );
    }
    #[test]
    fn dsp_stops_and_returns_its_graph_when_no_device_callback_ever_arrives() {
        let (graph, bindings) = chain(&[], wide()).unwrap();
        let (mut session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let (io, _capture, _output) = endpoints();
        let worker = spawn_dsp(audio, io, Arc::default(), wide());
        session.request_stop();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !worker.is_finished() {
            assert!(
                Instant::now() < deadline,
                "DSP did not stop independently of device callbacks"
            );
            std::thread::yield_now();
        }
        let _ = worker.join().unwrap();
        assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
        assert!(session.snapshot().unwrap().is_empty());
    }
    /// The graphed chain's stop answer, without a transport or a thread:
    /// the same request the rack makes on an edit reaches a chain that is
    /// being called — and the caller of `process` learns it, which is what
    /// the rack's tick reads as the worker-exit equivalent.
    #[test]
    fn a_graphed_chain_answers_a_stop_from_inside_the_callback() {
        let (graph, bindings) = chain(&[], wide()).unwrap();
        let (mut session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let levels = Arc::new(Levels::default());
        let mut dsp = GraphedDsp::new(audio, levels.clone(), wide());
        let in_left = [0.25f32; 64];
        let in_right = [-0.5f32; 64];
        let mut out_left = [1.0f32; 64];
        let mut out_right = [1.0f32; 64];
        assert!(
            dsp.process(&in_left, &in_right, &mut out_left, &mut out_right),
            "a live chain keeps going"
        );
        assert!(
            out_left.iter().all(|sample| *sample == 0.25)
                && out_right.iter().all(|sample| *sample == -0.5),
            "the empty rack is a straight wire, and the graphed road carries its frames"
        );
        assert_eq!(
            f32::from_bits(levels.input.load(Ordering::Relaxed)),
            0.25,
            "the meter moves on the graphed road exactly as it does on the worker's"
        );
        session.request_stop();
        assert!(
            !dsp.process(&in_left, &in_right, &mut out_left, &mut out_right),
            "the stop request answers from inside the callback's return"
        );
        drop(dsp);
        assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
    }
    /// A rack whose caller is a host rather than a device: no stream opened, no
    /// driver named, no thread started, and the frames from the caller's own
    /// hand. This is the arrangement a CLAP body drives, and — since a rack
    /// inside a rack differs from a rack inside a DAW only in who is holding it
    /// — the arrangement a nested rack runs on too.
    #[test]
    fn a_hosted_rack_runs_the_blocks_its_caller_hands_it() {
        let mut runtime = Runtime::hosted(Settings {
            // A backend and a device no machine could answer to. A rack that
            // opens devices stops here with the words it was saved with; a
            // hosted rack never looks, because its caller is the transport.
            backend: Some("no-such-driver".into()),
            input_device: Some("no such device".into()),
            sample_rate: Some(44_100.0),
            ..Settings::default()
        });
        settle(&mut runtime);
        assert!(runtime.audio_running());
        assert!(
            runtime.io.is_none(),
            "no transport was opened, because none was asked for"
        );
        assert!(
            !runtime.stopped(),
            "the chain is up, on a line the rack owns"
        );
        assert_eq!(
            runtime.route(),
            Route {
                input: Channels::Mono,
                input_rate: Some(44_100.0),
                output: Channels::Mono,
                output_rate: Some(44_100.0),
            },
            "the ends are what the cards ask for — one channel each way for a document \
             of silences — and one clock the caller named answers both ways"
        );
        let line = runtime
            .line()
            .expect("a hosted rack hands its caller the chain to run");
        let mut out_left = [7.0f32; 2];
        let mut out_right = [9.0f32; 2];
        assert!(
            line.drive(&[0.25, 0.75], &[-0.5, -1.0], &mut out_left, &mut out_right),
            "the chain spoke"
        );
        assert_eq!(out_left, [0.25, 0.75], "the empty rack is a straight wire");
        assert_eq!(
            out_right,
            [0.25, 0.75],
            "a mono IN jack is the one channel both hands of the engine are made from"
        );
        // The master meter reads the block's RMS over the one channel the route
        // feeds, so the frames this test handed the right hand are not in the
        // number — the same arithmetic the worker and the driver's callback make.
        let rms = ((0.25f64.powi(2) + 0.75f64.powi(2)) / 2.0).sqrt() as f32;
        assert_eq!(
            f32::from_bits(runtime.levels.input.load(Ordering::Relaxed)),
            rms,
            "the master meter moves on this road exactly as it does on the other two"
        );
        // The caller stands down. Nothing is left of the arrangement: the chain
        // answered its stop, the plugins were serviced once more and parked, and
        // no thread is joined because there was never one to join.
        runtime.stop_line();
        assert!(!runtime.audio_running());
        assert!(runtime.stopped());
        assert!(
            runtime.line().is_none(),
            "a rack that owes nobody a chain owes nobody a door either"
        );
    }
    /// A rack put at a door its caller made comes down and back up behind *that*
    /// door. This is the arrangement a host's `deactivate` and `activate` pair asks
    /// of a rack that compiles as a plugin: the caller's `process` holds the clone it
    /// was handed once, before there was a chain, and no later chain can be introduced
    /// to it any other way. A rack that opened its own transport has no such promise to
    /// keep — it makes a slot per open and lets it go with the open — which is why the
    /// test is made through [`Runtime::hosted_on`] rather than through the plain
    /// hosted rack above.
    #[test]
    fn a_rack_at_its_callers_door_comes_back_up_behind_the_same_door() {
        let door = GraphHandle::borrowed();
        let settings = Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        };
        let mut runtime = Runtime::hosted_on(settings.clone(), door.clone());
        settle(&mut runtime);
        let (mut out_left, mut out_right) = ([0.0f32; 2], [0.0f32; 2]);
        assert!(
            door.drive(&[0.5, 0.5], &[0.0, 0.0], &mut out_left, &mut out_right),
            "the caller's own handle reaches the chain"
        );
        assert_eq!(out_left, [0.5, 0.5]);
        // The caller has stopped asking for sound, so the rack comes down: no chain,
        // nothing running, and the door it was put at holding nothing.
        runtime.stop_line();
        settle(&mut runtime);
        assert!(runtime.stopped());
        assert!(
            !door.drive(&[0.5, 0.5], &[0.0, 0.0], &mut out_left, &mut out_right),
            "an empty door answers that it ran no chain"
        );
        assert_eq!(
            out_left,
            [0.0, 0.0],
            "and writes silence over the frames it did not run, so a caller plays nothing rather than whatever was in its buffers"
        );
        // The same caller asks for sound again, and the rack has no second door to put
        // the new chain behind — nor needs one.
        assert!(runtime.apply(settings).is_ok());
        settle(&mut runtime);
        assert!(runtime.audio_running());
        assert!(
            door.drive(&[0.25, 0.25], &[0.0, 0.0], &mut out_left, &mut out_right),
            "the handle the caller never stopped holding carries this chain too"
        );
        assert_eq!(out_left, [0.25, 0.25]);
        assert!(
            runtime
                .line()
                .expect("a rack with a chain up still hands its caller a door")
                .drive(&[0.125, 0.125], &[0.0, 0.0], &mut out_left, &mut out_right),
            "and the door the rack hands out is the caller's: a fresh one would be an \
             empty slot, answering that it ran nothing"
        );
        assert_eq!(out_left, [0.125, 0.125]);
    }

    /// The operator's own experiment, run before this file could help or stop it:
    /// `Nice Rack.clap` dropped onto a rack's canvas, so the rack doing the holding is
    /// a `Runtime` and not a test harness.
    ///
    /// Two copies of one crate run in this process to make that picture: the `Runtime`
    /// this binary was compiled with, and the one living inside the library it loads.
    /// That is what a rack hosting a rack does. The inner instance's chain is not, and
    /// cannot be, the outer's; what the outer has instead of reach is the state the
    /// inner one hands it, which is the second half of this test — and today it is the
    /// only thing a nested rack can be told at all, since it has no editor and no
    /// parameters and so no door an operator can knock on.
    ///
    /// Measured rather than assumed, because it is not what I expected: the inner rack
    /// answered the *first* block as a wire. Its chain went up during the outer rack's
    /// build, which is main-thread work, so nice-plug could answer the request on the
    /// spot — a nested rack is ready on its caller's first block rather than silent for
    /// one. The mid-session pump this leaves unexercised is pinned one level up, in
    /// `tests/rack_clap.rs`, where the first block *is* silence and a chain arrives only
    /// after the host has been asked back to its main thread.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP naming this repository's own built nice-rack export"]
    #[allow(unsafe_code)]
    fn a_rack_holding_a_rack_is_a_wire_the_holder_keeps() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP")
                .expect("Set NICE_RACK_TEST_CLAP to the rack's own CLAP export"),
        );
        // SAFETY: explicit test opt-in, and the named file is meant to be this
        // repository's own build of this rack.
        let entry =
            unsafe { nice_clap_host::Entry::load(&path) }.expect("the named CLAP should load");
        let class = entry
            .descriptors()
            .unwrap()
            .iter()
            .find(|plugin| plugin.id == "com.frost.nice-rack")
            .expect("the named export should be the rack itself")
            .id
            .clone();
        let card = |instance: nice_clap_host::Entry| {
            Card::new(
                NodeId(1),
                path.clone(),
                instance,
                class.clone(),
                "Nice Rack".into(),
                None,
            )
            .expect("the rack should agree to be a card")
        };
        let hosted = || Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        };

        let door = GraphHandle::borrowed();
        let mut outer = Runtime::hosted_on(hosted(), door.clone());
        settle(&mut outer);
        assert!(outer.wear(None, vec![card(entry.clone())], BTreeMap::new()));
        settle(&mut outer);
        assert!(outer.audio_running(), "{}", outer.message);
        assert_eq!(outer.cards.len(), 1, "the outer rack wears the inner one");

        // Blocks on a thread of their own, as a host plays them, and this thread
        // attending to the outer rack — which is the whole arrangement seen from the
        // inside: this thread is the inner rack's host's host, and the only one it has.
        let mut heard = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
        let mut rounds = 0;
        while rounds < 32 && !heard.0.iter().all(|&sample| sample == 0.5) {
            let line = door.clone();
            heard = std::thread::scope(|beat| {
                let player = beat.spawn(move || {
                    let played = [0.5f32; BLOCK];
                    let also = [-0.25f32; BLOCK];
                    let mut left = [0.0f32; BLOCK];
                    let mut right = [0.0f32; BLOCK];
                    assert!(
                        line.drive(&played, &also, &mut left, &mut right),
                        "the caller's door reaches the chain the outer rack built"
                    );
                    (left, right)
                });
                player.join().expect("the thread that played the block")
            });
            outer.tick();
            rounds += 1;
        }
        // Both jacks' law, applied twice, at the widths each rack opens at: the
        // outer takes the left of the pair it is handed, the inner is wired at the
        // same pair and answers with one hand, and the pair comes back out because
        // a mono mouth mirrors what it says — both hands carry what one channel
        // carries, which is what every transport's mono fold has always expected.
        assert!(
            heard.0.iter().all(|&sample| sample == 0.5)
                && heard.1.iter().all(|&sample| sample == 0.5),
            "the rack inside the rack was still saying nothing after {rounds} rounds: {:?}",
            heard.0.first()
        );

        // What the outer rack keeps for this card is the inner rack's own picture, which
        // is the entire reason the picture was moved out of the window: the outer rack
        // holds bytes it cannot read, and the next inner instance reads them as a rack.
        // And this is the assertion that keeps the wire above from proving nothing: a rack
        // with no cards in it is a wire too. A state save walks the chain's live instances
        // and asks each what it is, so an outer rack that had built nothing would answer
        // with an empty map rather than with somebody's picture.
        let saved = outer
            .session
            .as_mut()
            .expect("a rack with a chain up is holding its session")
            .save_states()
            .expect("the inner rack should answer a host that asks what it is");
        let held = String::from_utf8_lossy(
            saved
                .get(&NodeId(1))
                .expect("the card the outer rack wears should be the one it saves"),
        );
        assert!(held.contains("\"document\""), "{held}");
        assert!(
            held.contains("(plugins:[]"),
            "the nested rack loaded nothing of its own, which is the only reason this \
             picture ends at two: a hosted rack that went hunting for a file would be a \
             plugin reading somebody's working directory, and a rack card reading the \
             rack's own preset file would be a rack containing itself forever: {held}"
        );

        // And the bytes are a road, not a receipt: the same card worn by a second rack,
        // given what the first one said it was, is the same wire.
        let second = GraphHandle::borrowed();
        let mut again = Runtime::hosted_on(hosted(), second.clone());
        settle(&mut again);
        assert!(again.wear(None, vec![card(entry)], saved));
        settle(&mut again);
        let mut restored = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
        for _ in 0..32 {
            let line = second.clone();
            restored = std::thread::scope(|beat| {
                let player = beat.spawn(move || {
                    let played = [0.5f32; BLOCK];
                    let also = [-0.25f32; BLOCK];
                    let mut left = [0.0f32; BLOCK];
                    let mut right = [0.0f32; BLOCK];
                    line.drive(&played, &also, &mut left, &mut right);
                    (left, right)
                });
                player.join().expect("the thread that played the block")
            });
            again.tick();
            if restored.0.iter().all(|&sample| sample == 0.5) {
                break;
            }
        }
        assert!(
            restored.0.iter().all(|&sample| sample == 0.5)
                && restored.1.iter().all(|&sample| sample == 0.5),
            "the rack that came back from the bytes its holder kept should be the same \
             rack: {:?}",
            restored.0.first()
        );

        // Both come down, and the second level with them: the outer rack's chain is
        // what holds the inner instance, so an outer that stopped and left one behind
        // would be a rack leaking a plugin nobody can reach any more.
        for rack in [&mut outer, &mut again] {
            rack.close();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !rack.stopped() {
                rack.tick();
                assert!(Instant::now() < deadline, "{}", rack.message);
                std::thread::yield_now();
            }
        }
    }

    /// The same two racks, and the act an operator performs with them: the outer
    /// rack wears a card that is a rack, the chain is up at a stereo pair, and
    /// somebody inside that card moves its `IN` row to one channel. Nothing can
    /// cross the wall between them except the numbers the inner rack publishes,
    /// so those numbers are what this test watches the outer rack read: the card
    /// is asked to wear the pair the announcement names, and the plan is asked
    /// what it can wire with it. A hosted rack's wires run between its jacks, and
    /// it is those that move here; the jacks a caller sees are the pair that
    /// caller selected at the start and stay that pair, so the blocks keep
    /// arriving at a chain still running — one channel carried on two hands,
    /// which is how a mono mouth has always answered a pair of hands.
    ///
    /// The disagreement is written in rather than clicked: a rack's own document
    /// opens at one channel each way, while this card is aimed at the stereo pair
    /// an older rack's file would have carried, so the outer rack begins by
    /// wearing something its inner rack does not agree to be. That is the whole of
    /// the operator's experiment — a stereo rack around a rack that wants to be
    /// mono — without needing a window. The follow is then heard in three places:
    /// the message says which card moved and to what, the card's widths answer the
    /// announcement, and the sound keeps passing afterwards without the outer rack
    /// ever mentioning the matter again.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP naming this repository's own built nice-rack export"]
    #[allow(unsafe_code)]
    fn a_rack_inside_a_rack_moves_the_wire_around_it() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP")
                .expect("Set NICE_RACK_TEST_CLAP to the rack's own CLAP export"),
        );
        // SAFETY: explicit test opt-in, and the named file is meant to be this
        // repository's own build of this rack.
        let entry =
            unsafe { nice_clap_host::Entry::load(&path) }.expect("the named CLAP should load");
        let card = Card::new(
            NodeId(1),
            path.clone(),
            entry,
            crate::CLASS_ID.into(),
            "Nice Rack".into(),
            Some(Channels::Stereo),
        )
        .expect("the rack should agree to be a card worn at the stereo pair");
        assert_eq!(
            (card.inputs.count(), card.outputs.count()),
            (2, 2),
            "a rack aimed at a pair of hands wears it — otherwise this test proves nothing"
        );
        let outer = Settings {
            sample_rate: Some(48_000.0),
            preferences: crate::RackPreferences {
                input_width: Some(crate::Width::Stereo),
                output_width: Some(crate::Width::Stereo),
                ..crate::RackPreferences::default()
            },
            ..Settings::default()
        };
        let door = GraphHandle::borrowed();
        let mut outer = Runtime::hosted_on(outer, door.clone());
        settle(&mut outer);
        assert!(outer.wear(None, vec![card], BTreeMap::new()));
        settle(&mut outer);
        assert!(outer.audio_running(), "{}", outer.message);
        assert_eq!(
            (
                outer.cards[0].inputs.count(),
                outer.cards[0].outputs.count()
            ),
            (2, 2),
            "the outer rack's wires answer its own rows, not the wish inside the card — yet"
        );

        // The outer rack's beat, kept the way a host keeps one: a block played
        // through its door, then attention paid. A hosted chain comes down and
        // comes up between the caller's blocks, so every wait in this test drives
        // as it waits — a `settle` here would spin with nobody playing.
        let pump = {
            let door = door.clone();
            move || {
                let line = door.clone();
                std::thread::scope(|beat| {
                    beat.spawn(move || {
                        let played = [0.5f32; BLOCK];
                        let also = [-0.25f32; BLOCK];
                        let mut left = [0.0f32; BLOCK];
                        let mut right = [0.0f32; BLOCK];
                        let _ = line.drive(&played, &also, &mut left, &mut right);
                    });
                });
            }
        };
        // The announcement is read a quarter second at a time, so the rounds have
        // to outlast that before anything can move; the message is caught on the
        // beat it is said on, because the chain that arrives right after it writes
        // "Audio running" over everything, exactly as it does over a dropped
        // card's sentence.
        let mut said = String::new();
        let mut rounds = 0;
        while rounds < 64 && said.is_empty() {
            pump();
            outer.tick();
            if outer.message.contains("says it is") {
                said = outer.message.clone();
            }
            std::thread::sleep(Duration::from_millis(20));
            rounds += 1;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while outer.busy() {
            pump();
            outer.tick();
            assert!(Instant::now() < deadline, "{}", outer.message);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            said.contains("Nice Rack") && said.contains("mono in and mono out"),
            "the outer rack followed the inner one's ends without saying whose: {said}"
        );
        assert!(
            said.contains("Nice Rack") && said.contains("mono in and mono out"),
            "the outer rack followed the inner one's ends without saying whose: {said}"
        );
        assert_eq!(
            (
                outer.cards[0].inputs.count(),
                outer.cards[0].outputs.count()
            ),
            (1, 1),
            "the card wears the pair its rack inside asked for"
        );
        assert!(outer.audio_running(), "{}", outer.message);

        // And the follow is one gesture, not a loop: the same announcement heard
        // again is the rack hearing its own answer, so the beats after it find the
        // wires carrying what the rack inside said and leave the message alone —
        // while the sound keeps passing through the folded pair, one channel
        // carried on both hands.
        let message = outer.message.clone();
        for _ in 0..8 {
            let line = door.clone();
            std::thread::scope(|beat| {
                beat.spawn(move || {
                    // A mono signal carried on a pair of hands: the wire to the
                    // card folds the pair the way the fold law folds it, the rack
                    // inside passes it along as the wire it is, and the rack's own
                    // out end hands the same value back to both hands it answers.
                    let played = [0.5f32; BLOCK];
                    let mut left = [0.0f32; BLOCK];
                    let mut right = [0.0f32; BLOCK];
                    assert!(line.drive(&played, &played, &mut left, &mut right));
                    assert!(
                        left.iter().all(|&sample| sample == 0.5)
                            && right.iter().all(|&sample| sample == 0.5),
                        "the rack inside the rack is still a wire, now at one channel: {:?} {:?}",
                        left.first(),
                        right.first()
                    );
                });
            });
            outer.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            outer.message, message,
            "the follow said its piece and stopped"
        );
        assert_eq!(
            (
                outer.cards[0].inputs.count(),
                outer.cards[0].outputs.count()
            ),
            (1, 1),
            "and the wires stayed where the announcement put them"
        );

        outer.close();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !outer.stopped() {
            let line = door.clone();
            std::thread::scope(|beat| {
                beat.spawn(move || {
                    let silence = [0.0f32; BLOCK];
                    let mut left = [0.0f32; BLOCK];
                    let mut right = [0.0f32; BLOCK];
                    let _ = line.drive(&silence, &silence, &mut left, &mut right);
                });
            });
            outer.tick();
            assert!(Instant::now() < deadline, "{}", outer.message);
            std::thread::yield_now();
        }
    }

    /// The rack's file doors belong to its window, and this is what keeps them there.
    ///
    /// `persistence_path` starts as `None` for every rack and is named by exactly one
    /// piece of code: `gui.rs`, where a window decides where its own record lives. That
    /// is not tidiness. A rack that chose a path for itself would be a rack reading a
    /// picture nobody handed it — `Settings::path()` is the working directory plus a
    /// file name, and the standalone's record sits in it right now on every machine
    /// this rack runs on. And since a card can be a rack, a picture read from nowhere
    /// is a rack building racks out of whatever its caller's directory happened to
    /// hold: one level per read, with nobody left to ask. This is the door the depth
    /// cap would have needed a counting channel to police; it is cheaper to keep shut.
    ///
    /// The contrast is in the same test, because a rack that wrote nothing at all would
    /// pass it for the wrong reason: the second rack is handed the same file, and that
    /// one does change it.
    #[test]
    fn a_rack_with_no_window_opens_no_file_and_writes_no_file() {
        let dir = frost::scratch::claim("rack-without-a-window");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("nice-rack-settings.ron");
        let written = Settings {
            preferences: crate::RackPreferences {
                meter_gate_db: -20.0,
                ..Default::default()
            },
            ..Default::default()
        };
        written.save_to(&file).unwrap();
        let bytes = std::fs::read(&file).unwrap();

        let mut hosted = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        settle(&mut hosted);
        assert!(
            hosted.persistence_path.is_none(),
            "a rack with no window has no record of anywhere to put itself"
        );
        assert_ne!(
            hosted.meter_gate(),
            -20.0,
            "the rack wore a number out of a file nobody handed it: the only reading \
             of a settings file belongs to whoever opens the window"
        );
        // Every way this rack puts itself on disk, asked for on the same beat an
        // operator's edit would have asked for them.
        hosted.set_meter_gate(-33.0);
        hosted.persist();
        hosted.persist_document();
        hosted.tick();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            bytes,
            "a hosted rack wrote over the record its window would have owned"
        );
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "and left no file of its own beside it"
        );

        // And the save path is not broken, which is what makes the silence above mean
        // the `None` rather than a writer that never fires: the same rack, given the
        // path a window would have given it, reaches the disk.
        let mut owned = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        settle(&mut owned);
        owned.persistence_path = Some(file.clone());
        owned.set_meter_gate(-33.0);
        owned.persist();
        owned.persist_document();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(
            saved.preferences.meter_gate_db, -33.0,
            "a rack that owns its record writes it, so the rack above stayed quiet on purpose"
        );

        for rack in [&mut hosted, &mut owned] {
            rack.close();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !rack.stopped() {
                rack.tick();
                assert!(Instant::now() < deadline, "{}", rack.message);
                std::thread::yield_now();
            }
        }
    }

    /// An edit lands on a hosted rack whose caller is not playing, on the beat
    /// it was asked for. A device-backed chain in the same position — asked to
    /// stop, with no callback in sight — has to be waited out for three seconds
    /// before the rack will call the transport dead and build over it. A
    /// borrowed chain is answered by a block the rack runs itself, and that is
    /// the whole reason a rack inside a DAW can be edited while its transport is
    /// stopped: nothing it waits for belongs to the transport.
    #[test]
    fn an_edit_lands_on_a_hosted_rack_while_its_callers_transport_is_stopped() {
        let mut runtime = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        settle(&mut runtime);
        assert_eq!(
            runtime.route().input,
            Channels::Mono,
            "a document that never chose its ends takes one channel, in a host as anywhere else"
        );
        // The IN jack's width, asked for the way every other change is asked
        // for: through the one door, carrying the whole record. The OUT jack is
        // widened in the same ask because the chain is wired as a pair and the
        // drive below is the question "did both hands of a wider IN arrive" —
        // which needs a rack that answers with two hands to ask it of.
        assert!(
            runtime
                .apply(Settings {
                    preferences: crate::RackPreferences {
                        input_width: Some(crate::Width::Stereo),
                        output_width: Some(crate::Width::Stereo),
                        ..Default::default()
                    },
                    sample_rate: Some(48_000.0),
                    ..Settings::default()
                })
                .is_ok()
        );
        assert!(
            !runtime.audio_running(),
            "the chain came down inside the call that asked for another, over a caller that was not playing"
        );
        settle(&mut runtime);
        assert!(
            runtime.audio_running(),
            "and the wider chain is on the line"
        );
        assert_eq!(runtime.route().input, Channels::Stereo);
        let line = runtime.line().unwrap();
        let mut out_left = [0.0f32; 2];
        let mut out_right = [0.0f32; 2];
        assert!(line.drive(&[0.5, 0.25], &[-0.5, -0.25], &mut out_left, &mut out_right));
        assert_eq!(out_left, [0.5, 0.25]);
        assert_eq!(
            out_right,
            [-0.5, -0.25],
            "a stereo IN jack reads both hands the caller hands it"
        );
        // And the width travels with the document it was chosen in, which is how
        // a rack that asks for two channels in is still asking for them when
        // somebody else is holding it — an outer rack, or the host's state blob.
        assert_eq!(
            runtime.document_preferences().input_width,
            Some(crate::Width::Stereo)
        );
    }

    /// The two ends a hosted rack is wired for are its operator's to name, from the
    /// same page the meter's colour is named on — and an ask that cannot be wired is
    /// answered without a half-written rack left behind.
    ///
    /// The wide ask is already proven elsewhere: a stereo `IN` carries both hands a
    /// caller gives it. What is proven here is the door a row on that page arrives
    /// at, because the row is the only way the choice has ever reached a rack. A
    /// hosted rack's ends come from its document and nowhere else, so before this
    /// the two fields were written by tests and read by nothing a person could
    /// reach: a rack inside a host was whatever its fallback answered, by rule —
    /// today one channel each way, the first of the pairs the plugin presents, so
    /// the rule and the bus the host finds on an untouched instance say one thing.
    #[test]
    fn a_hosted_rack_is_asked_for_its_two_ends_and_a_second_ask_cannot_jump_the_queue() {
        let mut runtime = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        settle(&mut runtime);
        assert_eq!(
            (runtime.route().input, runtime.route().output),
            (Channels::Mono, Channels::Mono),
            "a document that never chose its ends is wired one channel each way, \
             the pair the plugin presents first"
        );
        // Both ends in one ask, which is how a row answers: the chain is wired as a
        // pair, so a page that sent one end alone would have to know the other.
        runtime
            .set_ends(Some(crate::Width::Stereo), Some(crate::Width::Mono))
            .expect("a rack with nothing running can be rewired");
        // An ask that arrives while that one is being answered is refused. The rack
        // does not queue a second rewiring behind the first: the ends it will be
        // wired for are decided by whichever ask it took, and the row says so.
        assert!(
            runtime
                .set_ends(Some(crate::Width::Mono), Some(crate::Width::Stereo))
                .is_err(),
            "the second ask is refused rather than queued behind the first"
        );
        settle(&mut runtime);
        assert!(runtime.audio_running(), "{}", runtime.message);
        assert_eq!(
            (runtime.route().input, runtime.route().output),
            (Channels::Stereo, Channels::Mono),
            "and the ask the rack took is the one it was wired for, not the last one asked"
        );
        assert_eq!(
            (
                runtime.document_preferences().input_width,
                runtime.document_preferences().output_width
            ),
            (Some(crate::Width::Stereo), Some(crate::Width::Mono)),
            "and they travel with the document they were chosen in"
        );
        // Asking for the ends the rack already has is not a reason to stop a chain.
        // A row picked without being changed is an ordinary click, and an ordinary
        // click does not cost the operator a gap in the audio.
        let before = runtime.applied.clone();
        runtime
            .set_ends(Some(crate::Width::Stereo), Some(crate::Width::Mono))
            .expect("the same answer is always allowed");
        assert!(
            !runtime.busy(),
            "and the rack did not go away to work it out"
        );
        assert_eq!(runtime.applied, before);
    }
    /// A chain comes up wearing the rack's own gain staging, with no window
    /// open to tell it to. Until now the canvas re-stated every trim and every
    /// break on every frame it drew, which is an arrangement a rack inside a
    /// host does not have: the saved input gain and the cable somebody pulled
    /// would simply have been absent, quietly, for whoever hosted it.
    #[test]
    fn a_chain_comes_up_wearing_the_racks_own_gain_staging() {
        let mut runtime = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        // Set before any chain exists, which is the state a saved rack is in
        // when its window opens: the numbers are the rack's, the slots are not.
        runtime.set_trim(MASTER_WIRE_KEY, false, -6.0);
        runtime.set_trim(0, true, 3.0);
        runtime.set_open_circuit(0, true, true);
        assert!(
            runtime.wires.gain_of(INPUT_WIRE_KEY).is_none(),
            "a rack with no chain has no wires to write to"
        );
        settle(&mut runtime);
        assert!(runtime.audio_running());
        assert_eq!(
            runtime.wires.gain_of(MASTER_WIRE_KEY),
            Some(linear_gain(-6.0)),
            "the OUT jack's trim is on the chain that just went out"
        );
        assert_eq!(
            runtime.wires.gain_of(INPUT_WIRE_KEY),
            Some(linear_gain(3.0)),
            "and so is the IN jack's"
        );
        assert!(
            runtime.wires.open_of(INPUT_WIRE_KEY),
            "a cable the rack holds out is still out after the chain is rebuilt"
        );
        // A live table is reached by the same setter on the spot, which is what
        // makes a drag audible on the frame it happens.
        runtime.set_open_circuit(0, true, false);
        assert!(!runtime.wires.open_of(INPUT_WIRE_KEY));
    }
    /// A whole picture arriving from outside a window — the door a host's state
    /// blob and an outer rack's card walk — takes the same route a preset does,
    /// and lands the same way: roster, gate, both jacks' gains, and every value
    /// where the sound is made. Nothing in this test has a window, a device or a
    /// plugin file in it, which is the point: the rack has to be able to do this
    /// alone.
    #[test]
    fn a_picture_worn_from_outside_a_window_arrives_whole() {
        let mut runtime = Runtime::hosted(Settings {
            sample_rate: Some(48_000.0),
            ..Settings::default()
        });
        settle(&mut runtime);
        let picture = crate::RackPreferences {
            meter_gate_db: -42.0,
            output_gain_db: -3.0,
            input_gain_db: 2.5,
            current_preset: Some("warm".into()),
            ..Default::default()
        };
        let mut no_loader = |_path: &Path| -> Result<Entry, String> {
            unreachable!("a rack whose picture names no cards loads nothing")
        };
        let built = roster(&picture, &mut no_loader).unwrap();
        assert!(runtime.wear_picture(Some("warm".into()), built, &picture));
        settle(&mut runtime);
        assert_eq!(runtime.meter_gate(), -42.0);
        assert_eq!(runtime.trim(MASTER_WIRE_KEY, false), Some(-3.0));
        assert_eq!(runtime.trim(0, true), Some(2.5));
        assert_eq!(
            runtime.preset_name.as_deref(),
            Some("warm"),
            "the name a load asked for arrives with the chain it asked for"
        );
        assert_eq!(
            runtime.wires.gain_of(MASTER_WIRE_KEY),
            Some(linear_gain(-3.0)),
            "and the chain that came up is running the picture, not just remembering it"
        );
        // Out through the same tongue it came in: this is the text a host keeps
        // for the instance, and what it hands back must be the picture again.
        assert_eq!(
            ron::from_str::<crate::RackPreferences>(&runtime.document_text()).unwrap(),
            picture
        );
    }
    /// A mono rack output on the graphed road gets the same mirrored frame
    /// the worker used to push: the backends' mono fold, `(l + r) * 0.5`,
    /// then returns the graph's left channel untouched.
    #[test]
    fn a_graphed_chain_mirrors_its_output_for_a_mono_route() {
        let (graph, bindings) = chain(&[], wide()).unwrap();
        let (mut session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let mut dsp = GraphedDsp::new(
            audio,
            Arc::new(Levels::default()),
            Route {
                output: Channels::Mono,
                ..wide()
            },
        );
        let mut out_left = [1.0f32; 8];
        let mut out_right = [1.0f32; 8];
        assert!(dsp.process(&[0.0; 8], &[0.0; 8], &mut out_left, &mut out_right));
        assert_eq!(out_right, out_left);
        drop(dsp);
        let _ = session.service();
    }
    #[test]
    fn dsp_preserves_stereo_and_retires_after_capture_stops() {
        let (graph, bindings) = chain(&[], wide()).unwrap();
        let (mut session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let (io, mut capture, mut output) = endpoints();
        for sample in [[0.25, -0.5], [0.75, -1.0]] {
            capture.push(sample).unwrap();
        }
        let worker = spawn_dsp(audio, io, Arc::default(), wide());
        let deadline = Instant::now() + Duration::from_secs(2);
        while output.slots() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        session.request_stop();
        let _ = worker.join().unwrap();
        assert_eq!(session.service().unwrap(), LiveStatus::Stopped);
        assert_eq!(output.pop().unwrap().0, [0.25, -0.5]);
        assert_eq!(output.pop().unwrap().0, [0.75, -1.0]);
    }
    /// One capture channel is one channel: the second hand of the transport's
    /// frame is dropped before the rack sees it, and the split the plan put at
    /// the `OUT` end is what fills both hands on the way back. The right-hand
    /// values the test pushed never reach the rack.
    #[test]
    fn dsp_feeds_the_rack_only_what_the_route_carries() {
        let route = Route::default();
        let (graph, bindings) = chain(&[], route).unwrap();
        let (session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let (io, mut capture, mut output) = endpoints();
        for sample in [[0.25, -0.5], [0.75, -1.0]] {
            capture.push(sample).unwrap();
        }
        let worker = spawn_dsp(audio, io, Arc::default(), route);
        let deadline = Instant::now() + Duration::from_secs(2);
        while output.slots() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        session.request_stop();
        let _ = worker.join().unwrap();
        assert_eq!(output.pop().unwrap().0, [0.25, 0.25]);
        assert_eq!(output.pop().unwrap().0, [0.75, 0.75]);
    }
    /// The other way round: a stereo rack onto a playback side that names one
    /// destination. The join inside the rack does the arithmetic — the mean of
    /// the two lanes, which is not the left lane the transport would have
    /// handed out had the rack stayed two-wide.
    #[test]
    fn dsp_joins_a_wide_rack_onto_a_narrow_route() {
        let route = Route {
            input: Channels::Stereo,
            input_rate: None,
            output: Channels::Mono,
            output_rate: None,
        };
        let (graph, bindings) = chain(&[], route).unwrap();
        assert_eq!(
            junctions(&graph).len(),
            1,
            "the join sits at the rack's own output jack"
        );
        let (session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let (io, mut capture, mut output) = endpoints();
        for sample in [[0.25, -0.5], [0.75, -1.0]] {
            capture.push(sample).unwrap();
        }
        let worker = spawn_dsp(audio, io, Arc::default(), route);
        let deadline = Instant::now() + Duration::from_secs(2);
        while output.slots() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        session.request_stop();
        let _ = worker.join().unwrap();
        assert_eq!(output.pop().unwrap().0, [-0.125, -0.125]);
        assert_eq!(output.pop().unwrap().0, [-0.125, -0.125]);
    }

    /// A quarter-rate sine whose every sample sits a quarter period away from
    /// a crest: the loudest sample is 0.707 while the signal itself reaches
    /// 1.0 between them. The meter has to report the signal, not the samples.
    #[test]
    fn published_peaks_are_true_peaks_not_loudest_samples() {
        let (graph, bindings) = chain(&[], wide()).unwrap();
        let (session, audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, BLOCK, &BTreeMap::new()).unwrap();
        let (io, mut capture, mut output) = endpoints();
        let tone: Vec<[f32; 2]> = (0..64)
            .map(|frame| {
                let sample = (std::f32::consts::FRAC_PI_4
                    + frame as f32 * std::f32::consts::FRAC_PI_2)
                    .sin();
                [sample, -sample]
            })
            .collect();
        for sample in &tone {
            capture.push(*sample).unwrap();
        }
        let levels = Arc::new(Levels::default());
        let worker = spawn_dsp(audio, io, Arc::clone(&levels), wide());
        let deadline = Instant::now() + Duration::from_secs(2);
        while levels.updated.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < deadline, "DSP never published levels");
            std::thread::yield_now();
        }
        session.request_stop();
        let _ = worker.join().unwrap();
        while output.pop().is_ok() {}
        let loudest_sample = tone
            .iter()
            .flatten()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        let input = f32::from_bits(levels.input_peak.load(Ordering::Relaxed));
        let out = f32::from_bits(levels.output_peak.load(Ordering::Relaxed));
        assert!((loudest_sample - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert!(input > 0.95 && input < 1.01, "input peak read {input}");
        assert!(out > 0.95 && out < 1.01, "output peak read {out}");
    }
    #[test]
    fn closing_before_audio_start_cancels_pending_open() {
        let mut runtime = Runtime::new(Settings::default());
        runtime.close();
        runtime.tick();
        assert!(runtime.stopped());
        assert!(!runtime.audio_running());
    }
    #[test]
    fn failed_apply_reports_the_error_and_restores_the_previous_configuration() {
        let mut runtime = Runtime::new(Settings::default());
        runtime.action = None;
        let previous = runtime.applied.clone();
        let (reply, answer) = bounded(1);
        let (send, result) = bounded(1);
        let wanted = Settings {
            backend: Some("core-audio".into()),
            ..Default::default()
        };
        runtime.opening = Some(Opening {
            result,
            action: Action {
                settings: wanted,
                cards: Vec::new(),
                reply: Some(reply),
                rollback: false,
            },
            since: Instant::now(),
        });
        send.send(Err("Input device 'Missing mic': device disconnected".into()))
            .unwrap();
        runtime.tick();
        assert!(
            answer
                .recv()
                .unwrap()
                .unwrap_err()
                .contains("device disconnected")
        );
        assert_eq!(runtime.applied, previous);
        assert!(runtime.action.as_ref().unwrap().rollback);
        let deadline = Instant::now() + Duration::from_secs(2);
        while runtime.busy() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(runtime.applied, previous);
        assert!(runtime.message.contains("device disconnected"));
    }

    /// What a cold rack does with the first dropped file, with no settings
    /// file to give it a backend. Nothing was ever chosen, so nothing ever
    /// ran: the chain is built, stopped again before its first block, and
    /// then written out by the automatic save two seconds later, which asks
    /// instances that never saw a callback for their state. Every step of
    /// that has to end in a message rather than a dead process, because it
    /// is what a first run does the moment a plugin is dropped on it. A
    /// second drop then asks the same cold controller to retire the session
    /// it built for the first, which is the first time anything inactive is
    /// actually taken down.
    ///
    /// `NICE_RACK_TEST_CLAP_2` names the second export; unset, the first
    /// stands in. Load `Nice NAM.clap` among the two and the run can die at
    /// the very end, after every assertion here passed, with an access
    /// violation no harness can report: the Windows application log names the
    /// faulting module `Nice NAM.clap_unloaded`, code executing out of a
    /// library the loader had already unmapped. `nice-nam/src/engine.rs`
    /// spawns a detached thread per instance which sleeps twenty
    /// milliseconds a lap and is never joined, so whether that thread is
    /// still inside the module when its last card releases the library is a
    /// race, and which of two orders loses it moves with the drop order. The
    /// rack's own work is what this test witnesses; keeping a thread inside a
    /// module shorter than the thread is the plugin's promise to keep.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository CLAP export"]
    #[allow(unsafe_code)]
    fn a_dropped_plugin_is_saved_before_audio_has_ever_run() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(
            NodeId(2),
            path.clone(),
            entry,
            class.clone(),
            "Test plugin".into(),
            None,
        )
        .unwrap();
        let file = frost::scratch::claim("rack-cold-drop").join("nice-rack-settings.ron");
        let _ = std::fs::remove_file(&file);

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        assert!(!runtime.audio_running());
        assert_eq!(runtime.message, "Audio off — choose a backend in settings");

        runtime.edit(vec![card]);
        settle(&mut runtime);
        assert_eq!(runtime.cards.len(), 1);
        assert!(!runtime.audio_running());

        runtime.persistence_path = Some(file.clone());
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(saved.preferences.plugins.len(), 1);
        assert_eq!(saved.preferences.plugins[0].class, class);
        assert!(!runtime.busy());

        // The second drop is its own case: the chain that never ran has to be
        // torn down and rebuilt around a second instance, so an inactive
        // session is retired for the first time rather than merely dropped,
        // and a second entry is loaded beside the first. `NICE_RACK_TEST_CLAP_2`
        // names another export; unset, the same file stands in for it.
        let second_path = std::env::var_os("NICE_RACK_TEST_CLAP_2")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.clone());
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let second_entry = unsafe { nice_clap_host::Entry::load(&second_path).unwrap() };
        let second_class = second_entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the second test export contains at least one plugin")
            .id
            .clone();
        let second = Card::new(
            NodeId(4),
            second_path.clone(),
            second_entry,
            second_class.clone(),
            "Second plugin".into(),
            None,
        )
        .unwrap();
        let mut cards = runtime.cards.clone();
        cards.push(second);
        runtime.edit(cards);
        settle(&mut runtime);
        assert_eq!(runtime.cards.len(), 2);
        assert!(!runtime.audio_running());
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(saved.preferences.plugins.len(), 2);
        assert_eq!(saved.preferences.plugins[1].class, second_class);
        assert!(!runtime.busy());
        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    /// A card the rack already owns is asked to wear the wire it is dragged
    /// onto, through the same config list a visiting card is asked through. The
    /// door offers the console pair and one lane, so one card reports whichever
    /// bus the wire carries: asked for stereo it answers stereo, asked for mono
    /// it answers mono, and the graph wires it on the strength of that answer —
    /// a door wearing stereo on a rack that is mono at both ends is handed
    /// circles at the rack's own ends rather than a refusal, and the same door
    /// back on its lane needs no circle at all. `NICE_RACK_TEST_CLAP` names the
    /// built nice-gate export, the one bundle here that wears either bus.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository CLAP export"]
    #[allow(unsafe_code)]
    fn a_card_dragged_onto_another_wire_is_asked_to_wear_it() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        // The card starts as a drop aimed at a mono lane leaves it.
        let mut door = Card::new(
            NodeId(2),
            path,
            entry,
            class,
            "Door".into(),
            Some(Channels::Mono),
        )
        .unwrap();
        assert_eq!(
            (door.inputs, door.outputs),
            (Channels::Mono, Channels::Mono),
            "the door came in wearing the lane"
        );
        assert_eq!(
            door.take_width(Channels::Stereo),
            (Channels::Stereo, Channels::Stereo),
            "dragged onto the pair, the door answers with the pair"
        );
        assert_eq!(
            (door.inputs, door.outputs),
            (Channels::Stereo, Channels::Stereo),
            "and keeps that as the shape the rack draws and wires"
        );
        let lane = Route {
            input: Channels::Mono,
            input_rate: None,
            output: Channels::Mono,
            output_rate: None,
        };
        // The graph takes the card's word, and a stereo door on a rack that is
        // mono at both ends is legal rather than refused: making the pair on
        // the way in and taking it apart again on the way out are the rack's
        // two own places, so it puts a circle there and not in the middle of
        // anybody's wire.
        let (graph, _) =
            chain(&[door.clone()], lane).expect("a stereo door still wires onto a mono rack");
        assert_eq!(
            junctions(&graph)
                .iter()
                .map(|circle| (circle.inputs, circle.outputs))
                .collect::<Vec<_>>(),
            vec![
                (Channels::Mono, Channels::Stereo),
                (Channels::Stereo, Channels::Mono),
            ],
            "one circle at each end of the rack, none between cards"
        );
        // And back onto the lane it puts mono on again, with no circle left.
        assert_eq!(
            door.take_width(Channels::Mono),
            (Channels::Mono, Channels::Mono),
            "dragged back onto the lane, it wears the lane"
        );
        let (graph, _) = chain(&[door], lane).expect("the mono door runs the mono rack");
        assert_eq!(junctions(&graph), vec![], "no conversion anywhere");
    }
    /// What refusing a wrong-width drop actually gives the operator: the
    /// rack answers at the drop, names the card, says which width it wanted
    /// and which wire it was handed, and the arrangement that was already
    /// playing is untouched — no sound stops to discover a wiring mistake
    /// the canvas could have pointed at. Then the same card dropped at the
    /// head, where the rack still carries the device's own mono, is taken
    /// as the mono plugin it is, and the rack's own split goes away.
    ///
    /// The two exports have to disagree about width, which is what
    /// `NICE_RACK_TEST_CLAP_WIDE` and `NICE_RACK_TEST_CLAP_NARROW` are
    /// for: in this repository those are `Nice Pi-Fase.clap`, the one
    /// bundle that takes stereo and answers in stereo, and `Nice NAM.clap`,
    /// the one bundle with a single input. Either one unset, there is
    /// nothing to refuse and the test declines rather than assert nothing.
    /// The accepted half builds one NAM instance, so the unload race
    /// documented on [`a_dropped_plugin_is_saved_before_audio_has_ever_run`]
    /// can kill the process after every assertion here has passed.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP_WIDE, and NICE_RACK_TEST_CLAP_NARROW to witness the refusal"]
    #[allow(unsafe_code)]
    fn a_mono_card_dropped_on_a_stereo_wire_is_refused_where_it_stands() {
        let Some(wide_path) = std::env::var_os("NICE_RACK_TEST_CLAP_WIDE").map(PathBuf::from)
        else {
            return;
        };
        let Some(narrow_path) = std::env::var_os("NICE_RACK_TEST_CLAP_NARROW").map(PathBuf::from)
        else {
            return;
        };
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let wide_entry = unsafe { nice_clap_host::Entry::load(&wide_path).unwrap() };
        let wide_class = wide_entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the wide test export contains at least one plugin")
            .id
            .clone();
        let wide = Card::new(
            NodeId(2),
            wide_path,
            wide_entry,
            wide_class,
            "Stereo card".into(),
            None,
        )
        .unwrap();
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let narrow_entry = unsafe { nice_clap_host::Entry::load(&narrow_path).unwrap() };
        let narrow_class = narrow_entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the narrow test export contains at least one plugin")
            .id
            .clone();
        let narrow = Card::new(
            NodeId(3),
            narrow_path,
            narrow_entry,
            narrow_class,
            "Mono card".into(),
            None,
        )
        .unwrap();
        // Both halves of the test are statements about these bundles'
        // widths, so they are pinned rather than assumed: a harness that
        // pointed either variable at the wrong export would otherwise watch
        // a legal rack sail through the refusal assertion, or a refused one
        // fail the accepted one, with the rack nowhere in the complaint.
        assert_eq!(
            (wide.inputs, wide.outputs),
            (Channels::Stereo, Channels::Stereo),
            "NICE_RACK_TEST_CLAP_WIDE should name a stereo-in, stereo-out export, Nice Pi-Fase"
        );
        assert_eq!(
            (narrow.inputs, narrow.outputs),
            (Channels::Mono, Channels::Stereo),
            "NICE_RACK_TEST_CLAP_NARROW should name the mono-in export, Nice NAM"
        );

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        // The rack the drop lands on is the default route: one channel in,
        // stereo out, so even with no cards at all it is already splitting
        // its wire — the place a drop can land "right of the split".
        assert_eq!(
            runtime.junctions(),
            Some(vec![Junction {
                id: NodeId(u64::MAX - 1),
                inputs: Channels::Mono,
                outputs: Channels::Stereo,
                from: None,
                to: None,
            }]),
            "the empty rack on the default route shows its split"
        );

        // Dropped last, the mono card sits on the stereo wire leaving the
        // stereo card. The rack refuses: nothing arrives, and the reason
        // names the card and both widths.
        runtime.edit(vec![wide.clone(), narrow.clone()]);
        assert!(
            runtime.cards.is_empty(),
            "a refused arrangement never arrives"
        );
        assert_eq!(
            runtime.message,
            format!(
                "{} needs a mono input — the wire feeding it is stereo",
                narrow.name
            )
        );

        // Dropped first, the same card takes the device's own mono before
        // anything has been split; its stereo pair is what the rack runs on
        // anyway, so the rack needs no conversion of its own at all.
        runtime.edit(vec![narrow, wide]);
        settle(&mut runtime);
        assert_eq!(runtime.cards.len(), 2);
        assert_eq!(runtime.junctions(), Some(vec![]));
        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    /// The same two exports, dropped in the order that cannot be wired without
    /// a conversion: the stereo pair leaving the wide card arriving at the card
    /// that takes one channel. Above, that arrangement is refused; here the rack
    /// seats it, because the drop asks the plan the same question and the plan
    /// answers with the fold it needs. Three things are on trial: the arrangement
    /// arrives, the fold is the only thing that changed about it, and the rack's
    /// own file says so — a fold the operator can see drawn on the wire has to be
    /// in the text the rack reloads from, or the circle walks away from the next
    /// launch and the card comes back refused.
    ///
    /// The two halves are ordered the way the refusal test above orders them: the
    /// refused shape is the empty rack's, and the accepted half is last because it
    /// builds a mono-input instance and the unload race documented on
    /// [`a_dropped_plugin_is_saved_before_audio_has_ever_run`] can kill the process
    /// after every assertion here has passed.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP_WIDE, and NICE_RACK_TEST_CLAP_NARROW to witness the fold"]
    #[allow(unsafe_code)]
    fn a_card_dropped_where_the_widths_disagree_is_seated_wearing_a_fold() {
        let Some(wide_path) = std::env::var_os("NICE_RACK_TEST_CLAP_WIDE").map(PathBuf::from)
        else {
            return;
        };
        let Some(narrow_path) = std::env::var_os("NICE_RACK_TEST_CLAP_NARROW").map(PathBuf::from)
        else {
            return;
        };
        let card = |id: NodeId, path: PathBuf, entry: Entry, name: &str| {
            let class = entry
                .descriptors()
                .unwrap()
                .first()
                .expect("the test export contains at least one plugin")
                .id
                .clone();
            Card::new(id, path, entry, class, name.into(), None).unwrap()
        };
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let wide = card(
            NodeId(2),
            wide_path.clone(),
            unsafe { nice_clap_host::Entry::load(&wide_path).unwrap() },
            "Stereo card",
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let narrow = card(
            NodeId(3),
            narrow_path.clone(),
            unsafe { nice_clap_host::Entry::load(&narrow_path).unwrap() },
            "Mono card",
        );
        // The whole test is a statement about these two bundles' widths, so they
        // are pinned rather than assumed, exactly as the refusal test pins them:
        // a harness pointing either variable at another export would otherwise
        // watch an arrangement that never disagreed sail through as a fold.
        assert_eq!(
            (wide.inputs, wide.outputs),
            (Channels::Stereo, Channels::Stereo),
            "NICE_RACK_TEST_CLAP_WIDE should name a stereo-in, stereo-out export, Nice Pi-Fase or Nice Gate"
        );
        assert_eq!(
            (narrow.inputs, narrow.outputs),
            (Channels::Mono, Channels::Stereo),
            "NICE_RACK_TEST_CLAP_NARROW should name the mono-in export, Nice NAM"
        );

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        let route = runtime.route();
        let (cards, folds) =
            crate::runtime::seat(vec![wide.clone(), narrow.clone()], route).expect("it is seated");
        assert_eq!(
            folds,
            vec![WidthConflict {
                card: narrow.id,
                wire: Channels::Stereo,
                wants: Channels::Mono,
            }],
            "the plan named the card and both widths, and the rack folded that wire"
        );
        // The same sentence the refusal is, with a different ending.
        assert_eq!(
            crate::runtime::folded(&cards, &folds),
            "Mono card takes a mono input — the rack folds the stereo wire feeding it"
        );
        // The wish is on the card that asked, and nowhere else.
        let root = flow(&cards).unwrap();
        assert!(root.folds(narrow.id.0) && !root.folds(wide.id.0));

        assert!(
            runtime.edit(cards),
            "the rack takes what the plan agreed to"
        );
        settle(&mut runtime);
        assert_eq!(runtime.cards.len(), 2, "the arrangement arrives");
        // The rack's own route is a mono in and a stereo out, so the graph has
        // two circles on it: the split at the `IN` jack the wide card drinks,
        // which was always there, and the fold between the two cards, which is
        // what the wish bought. The tail needs none: the mono card answers with a
        // pair, which is what the rack runs on.
        assert_eq!(
            runtime.junctions(),
            Some(vec![
                Junction {
                    id: NodeId(u64::MAX - 1),
                    inputs: Channels::Mono,
                    outputs: Channels::Stereo,
                    from: None,
                    to: Some(NodeId(2)),
                },
                Junction {
                    id: NodeId(u64::MAX - 2),
                    inputs: Channels::Stereo,
                    outputs: Channels::Mono,
                    from: Some(NodeId(2)),
                    to: Some(NodeId(3)),
                },
            ]),
            "one fold, on the wire between the cards that disagree, and nothing else new"
        );

        // And the file the rack reloads from says the same thing: the word is
        // written, it is written on the right card, and re-planning the document
        // that was just written gives back the circles the rack is showing.
        let text = runtime.document_text();
        assert!(text.contains("fold:true"), "{text}");
        let picture: crate::RackPreferences = ron::from_str(&text).unwrap();
        let saved = picture
            .plugins
            .iter()
            .find_map(|plugin| plugin.routing.clone())
            .expect("a rack with cards writes its expression");
        assert!(saved.folds(narrow.id.0), "the fold is in the file");
        assert!(!saved.folds(wide.id.0), "and only on the card that asked");
        let shapes = runtime
            .cards
            .iter()
            .map(|card| (card.id.0, (card.inputs, card.outputs)))
            .collect();
        assert_eq!(
            junctions(&plan_flow(&saved, &shapes, route).expect("the saved document still wires")),
            runtime.junctions().unwrap(),
            "the rack reloads the rack it was"
        );

        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    /// The gain staging belongs to the arrangement, so a rack whose output
    /// wire was pulled down 6 dB comes back with that wire at −6 dB, and the
    /// operator does not rediscover their levels by ear after every launch.
    /// This runs on the same cold controller the drop test above uses — no
    /// backend chosen, no audio ever started — because what is on trial is the
    /// record and not the sound.
    ///
    /// The shape of the test is deliberate: a trim is changed with nothing
    /// else about the rack touched, and the file is rewritten by the ordinary
    /// two second debounce inside [`Runtime::tick`], exactly as it happens
    /// when someone drags a white line and walks away. A save forced through
    /// `persist` would prove far less, because the GUI is the only thing that
    /// calls it and `persist` knows nothing about where a trim came from.
    ///
    /// The last part is the half of the request that says *without the
    /// clipping state*: a rack saved while every meter in it was red has to
    /// resume green. Nothing about a latch is written out, so the check is
    /// that the file does not mention one.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository CLAP export"]
    #[allow(unsafe_code)]
    fn the_gain_staging_comes_back_with_the_rack() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(
            NodeId(2),
            path,
            entry,
            class.clone(),
            "Test plugin".into(),
            None,
        )
        .unwrap();
        let file = frost::scratch::claim("rack-gain-staging").join("nice-rack-settings.ron");
        let _ = std::fs::remove_file(&file);

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        runtime.edit(vec![card]);
        settle(&mut runtime);
        runtime.persistence_path = Some(file.clone());
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(saved.preferences.plugins.len(), 1);
        assert_eq!(
            (
                saved.preferences.plugins[0].gain_in,
                saved.preferences.plugins[0].gain_out
            ),
            (0.0, 0.0),
            "a card dragged in this session is remembered at unity"
        );

        runtime.set_trim(2, true, -6.0);
        runtime.set_trim(2, false, 3.5);
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(saved.preferences.plugins.len(), 1, "one card, still");
        assert_eq!(saved.preferences.plugins[0].class, class);
        assert_eq!(saved.preferences.plugins[0].gain_out, -6.0);
        assert_eq!(saved.preferences.plugins[0].gain_in, 3.5);

        // Back into a controller that never saw the drag, which is what a
        // resume is: the trims arrive as file data and are clamped on the way
        // in, so a hand-edited file cannot smuggle a trim outside the range
        // the GUI can draw.
        let remembered = remembered_trims(&saved.preferences.plugins);
        assert_eq!(remembered.get(&(2, true)).copied(), Some(-6.0));
        assert_eq!(remembered.get(&(2, false)).copied(), Some(3.5));
        let wild = remembered_trims(&[crate::SavedPlugin {
            routing: None,
            gain_in: 900.0,
            gain_out: f32::NAN,
            ..saved.preferences.plugins[0].clone()
        }]);
        assert_eq!(
            wild.get(&(2, false)).copied(),
            Some(crate::TRIM_DB),
            "a number past the range is drawn at the end of it"
        );
        assert_eq!(
            wild.get(&(2, true)),
            None,
            "and a `NaN` is no record at all, so the meter falls back to the engine"
        );

        // A break is remembered the same way, and needs no comparison of its
        // own to be noticed: it rides on the card it belongs to, so throwing a
        // switch is enough to make the cards differ from the last thing
        // written. This is the part of the request that says *of course* — a
        // rack left with a cable pulled is that rack, and a resume that
        // quietly closed it would be rewiring the thing behind the operator.
        runtime.set_open_circuit(2, true, true);
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert!(
            saved.preferences.plugins[0].open_out,
            "the cable left broken comes back broken"
        );
        assert!(
            !saved.preferences.plugins[0].open_in,
            "and its neighbour still says the other one carries"
        );
        assert_eq!(
            remembered_opens(&saved.preferences.plugins),
            [(2u64, true)].into_iter().collect::<BTreeSet<_>>()
        );
        runtime.set_open_circuit(2, true, false);
        assert!(
            !runtime.open_circuit(2, true),
            "closing a wire takes the record away rather than arguing with it"
        );

        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            !text.contains("clip") && !text.contains("latch"),
            "the saved rack holds gain staging and no clipping state: {text}"
        );

        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    /// The OUT jack's trim is remembered the way a card's wire trims are, and
    /// needs no plugin to prove it: it rides in the same map, goes through the
    /// same clamping door on the way in from a file, and is one of the numbers
    /// [`Runtime::persist_document`] writes back out. The rack here has no cards and no
    /// backend at all — what is on trial is the record, and a master trim
    /// before the first plugin is a record like any other.
    #[test]
    fn the_output_trim_comes_back_with_the_rack() {
        let file = frost::scratch::claim("rack-output-gain").join("nice-rack-settings.ron");
        let _ = std::fs::remove_file(&file);

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        assert_eq!(
            runtime.trim(u64::MAX, false),
            Some(0.0),
            "every file states an output gain, defaulted or not, so even a \
             rack as new as this file holds its master record, at unity"
        );
        runtime.persistence_path = Some(file.clone());

        // The ordinary debounce, as when somebody drags the white line on
        // the OUT jack and walks away. Nothing else about the rack moved, so
        // it is the master trim alone that makes the file worth rewriting.
        runtime.set_trim(u64::MAX, false, -4.5);
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert!(saved.preferences.plugins.is_empty(), "no cards, still");
        assert_eq!(saved.preferences.output_gain_db, -4.5);

        // A resume: the number comes out of the file and into the same map a
        // card's trim arrives in, which is what the GUI reads every frame.
        let resumed = Runtime::new(saved);
        assert_eq!(resumed.trim(u64::MAX, false), Some(-4.5));

        // And the two rules a card's trims follow, one key over: a number
        // past the end of the track is drawn at the end of it, and a number
        // that is not a number is no record at all.
        let wild = Settings {
            preferences: crate::RackPreferences {
                output_gain_db: 900.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            Runtime::new(wild).trim(u64::MAX, false),
            Some(crate::TRIM_DB)
        );
        let wild = Settings {
            preferences: crate::RackPreferences {
                output_gain_db: f32::NAN,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Runtime::new(wild).trim(u64::MAX, false), None);
    }
    /// The IN jack's trim, kept the same way one jack over: it rides the card
    /// trims' map under the capture node's id, comes back out of the file on
    /// resume, clamps at the ends of the track and takes no `NaN` record —
    /// the same four rules [`Runtime`] already keeps for the master trim,
    /// checked here without a single card or backend.
    #[test]
    fn the_input_trim_comes_back_with_the_rack() {
        let file = frost::scratch::claim("rack-input-gain").join("nice-rack-settings.ron");
        let _ = std::fs::remove_file(&file);

        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        assert_eq!(
            runtime.trim(0, true),
            Some(0.0),
            "every file states an input gain, defaulted or not, so even a \
             rack as new as this file holds its capture record, at unity"
        );
        runtime.persistence_path = Some(file.clone());

        // The same ordinary debounce as the master's: nothing else about the
        // rack moved, so it is the input trim alone that rewrites the file.
        runtime.set_trim(0, true, 3.0);
        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert!(saved.preferences.plugins.is_empty(), "no cards, still");
        assert_eq!(saved.preferences.input_gain_db, 3.0);
        assert_eq!(saved.preferences.output_gain_db, 0.0, "one jack moved");

        // A resume: the number comes out of the file and into the same map a
        // card's trim arrives in, under the capture's own key.
        let resumed = Runtime::new(saved);
        assert_eq!(resumed.trim(0, true), Some(3.0));

        // And the same two rules as everywhere else on the track.
        let wild = Settings {
            preferences: crate::RackPreferences {
                input_gain_db: -900.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Runtime::new(wild).trim(0, true), Some(-crate::TRIM_DB));
        let wild = Settings {
            preferences: crate::RackPreferences {
                input_gain_db: f32::NAN,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Runtime::new(wild).trim(0, true), None);
    }
    /// What a remembered break is made of, checked without a plugin: the file
    /// says which of a card's two cables it left broken, and the controller
    /// turns that into the set the GUI asks. The two sides are keyed apart the
    /// way the trims are, because they are different cables — breaking the wire
    /// into a card does not break the wire out of it, and a record that could
    /// not tell them apart could not be trusted to draw the gap in the right
    /// place.
    #[test]
    fn a_remembered_break_names_the_cable_and_not_the_card() {
        let saved = crate::SavedPlugin {
            routing: None,
            id: 7,
            stage: 1,
            branch: None,
            span: None,
            width: None,
            path: "/plugins/tuner.clap".into(),
            class: "same-class".into(),
            name: "Tuner".into(),
            state: None,
            editor: None,
            gain_in: 0.0,
            gain_out: 0.0,
            open_in: true,
            open_out: false,
            // The operation on the opposite side of the same card, so the
            // reader is asked whether it keys the phase by the cable as
            // strictly as it keys the break.
            invert_in: false,
            invert_out: true,
            // And the reading mode, on the side opposite the phase's, so the
            // reader is asked to key it by the cable and not by habit.
            hot_in: true,
            hot_out: false,
            bypassed: false,
            paused: false,
        };
        let opens = remembered_opens(std::slice::from_ref(&saved));
        assert!(opens.contains(&(7, false)), "the side the file names");
        assert!(!opens.contains(&(7, true)), "and only that side");
        assert_eq!(opens.len(), 1, "a closed cable is no record at all");
        let flips = remembered_polarity(std::slice::from_ref(&saved));
        assert!(flips.contains(&(7, true)), "the side the file names");
        assert!(!flips.contains(&(7, false)), "and only that side");
        assert_eq!(flips.len(), 1, "a meter as written is no record at all");
        let hot = remembered_hot(std::slice::from_ref(&saved));
        assert!(hot.contains(&(7, false)), "the side the file names");
        assert!(!hot.contains(&(7, true)), "and only that side");
        assert_eq!(hot.len(), 1, "a meter reading plain is no record at all");

        // A file from before the feature names nothing, which is the empty set
        // and not a rack full of silent wires.
        let before = crate::SavedPlugin {
            routing: None,
            open_in: false,
            ..saved
        };
        assert!(remembered_opens(&[before]).is_empty());

        // And the controller's own copy answers the same way the file does,
        // including on the way back to closed.
        let mut runtime = Runtime::new(Settings::default());
        assert!(
            !runtime.open_circuit(7, false),
            "a fresh rack breaks nothing"
        );
        runtime.set_open_circuit(7, false, true);
        assert!(runtime.open_circuit(7, false));
        assert!(!runtime.open_circuit(7, true));
        runtime.set_open_circuit(7, false, false);
        assert!(!runtime.open_circuit(7, false));
        // And the rack's own copy of the phase answers the same way: a
        // fresh rack inverts nothing, and each terminal holds its own
        // operation while the other keeps passing on as written.
        assert!(!runtime.inverted(7, false) && !runtime.inverted(7, true));
        runtime.set_polarity(7, true, true);
        assert!(runtime.inverted(7, true));
        assert!(!runtime.inverted(7, false));
        runtime.set_polarity(7, true, false);
        assert!(!runtime.inverted(7, true));
    }
    /// A window that stopped answering the moment a second plugin was dropped
    /// on it, with a backend chosen in Settings and the devices therefore
    /// open, is not a crashed program: every interaction the rack offers, the
    /// drop queue first of all, waits for the controller to stop being busy,
    /// so a controller that never settles is a window that answers nothing.
    /// This is the only test in the tree that hands the controller real
    /// devices instead of the dummy backend, and it opens whatever this
    /// machine has, which is why it stays opt-in. What it requires is not
    /// that this machine's audio driver answers, but that the controller
    /// always comes to rest and says why when it does not. The second file is
    /// opened with the first chain already processing, because that is the
    /// moment the report names.
    ///
    /// `NICE_RACK_TEST_LINGER` holds the process open that many milliseconds
    /// after the devices are at rest, because the answer it gives is not about
    /// this test: a run that prints the linger line and exits cleanly released
    /// this machine's ASIO driver safely, and a run that stops during the
    /// linger, after every assertion here passed, died in
    /// `nativeinstrumentsusbaudioasio_x` at an address the loader had already
    /// unmapped — the driver's own thread executing after its library was
    /// released, which nothing on this side can order.
    #[test]
    #[ignore = "opens this machine's real audio devices; needs NICE_RACK_TEST_CLAP"]
    #[allow(unsafe_code)]
    fn a_second_drop_while_the_devices_are_open_settles_again() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let first = Card::new(
            NodeId(2),
            path.clone(),
            entry,
            class.clone(),
            "First plugin".into(),
            None,
        )
        .unwrap();
        let second_path = std::env::var_os("NICE_RACK_TEST_CLAP_2")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.clone());

        // The report is about the rack as it is actually run, on the devices
        // that were actually chosen, so the settings come from the file the
        // rack writes.
        let settings = rack_settings();
        let mut runtime = Runtime::new(settings);
        settle(&mut runtime);
        // A driver may refuse this machine for a reason of its own — no input,
        // no such driver — and a refusal is a message, which is the behaviour
        // under test as much as an opening is.
        let opened = runtime.audio_running();
        mark(&format!("devices asked for, audio = {opened}"), &runtime);

        runtime.edit(vec![first]);
        settle(&mut runtime);
        mark("first card applied", &runtime);
        assert_eq!(runtime.cards.len(), 1, "{}", runtime.message);

        // Isolate: a second drop rebuilds the chain, and this asks whether the
        // rebuild alone is enough, with the same one card in it and no second
        // library opened at all. Six of them, because the failure may be one
        // teardown in particular or simply the nth one.
        for lap in 2..=7 {
            let again = runtime.cards.clone();
            runtime.edit(again);
            settle(&mut runtime);
            mark(
                &format!("chain rebuilt with the same card, lap {lap}"),
                &runtime,
            );
        }

        // The report is a drop made while the first chain was already making
        // sound, so this is where the second file is opened: a native library
        // loaded, its plugins asked for, one of them instantiated, all of it
        // with the audio thread inside the first plugin. Opened here, on this
        // thread, because it is where the rack opens a dropped file: the event
        // loop drains the queue on the thread that draws, and a plugin loaded
        // somewhere else is not what the application does.
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&second_path).unwrap() };
        let second_class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the second test export contains at least one plugin")
            .id
            .clone();
        let second = Card::new(
            NodeId(4),
            second_path,
            entry,
            second_class,
            "Second plugin".into(),
            None,
        )
        .unwrap();
        mark("second plugin opened", &runtime);

        let mut cards = runtime.cards.clone();
        cards.push(second);
        runtime.edit(cards);
        settle(&mut runtime);
        mark("second card applied", &runtime);
        assert_eq!(runtime.cards.len(), 2, "{}", runtime.message);
        if opened {
            assert!(
                runtime.audio_running(),
                "the second drop took the audio down: {}",
                runtime.message
            );
        }

        mark("asking for the devices to close", &runtime);
        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !runtime.stopped() {
            runtime.tick();
            assert!(
                Instant::now() < deadline,
                "the devices never came to rest: {}",
                runtime.message
            );
            std::thread::yield_now();
        }
        mark("devices at rest", &runtime);
        // Where does the process die? The close above hands the streams to a
        // thread which releases the devices, and a driver whose own threads
        // outlive its module faults when it likes, in a library the loader has
        // already unmapped. Lingering tells the two apart from the output
        // alone: a run that stops here died with the driver it had just
        // released, a run that prints the last line died on its way out.
        let linger = std::env::var("NICE_RACK_TEST_LINGER")
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .unwrap_or(0);
        if linger > 0 {
            std::thread::sleep(Duration::from_millis(linger));
            println!("  + linger of {linger} ms over");
        }
    }
    /// The rack writes what it holds into its settings file, so a chain that is
    /// still standing in the rack is what gets written out. A retreat that
    /// aimed at the state `Runtime::new` started from held nothing, and the
    /// save two seconds later wrote an empty rack over a saved one: a chain the
    /// user never removed went with a driver that had simply refused to open.
    /// This is the case a rack meets on a machine where another program holds
    /// the interface — this machine's ASIO driver belongs to REAPER while it
    /// runs — and it is the reason the rack came back empty after a launch that
    /// had said nothing but an error about devices. The chain the refused
    /// opening came with is what the rack keeps, on the devices it can name:
    /// none.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository CLAP export"]
    #[allow(unsafe_code)]
    fn a_refused_opening_keeps_the_chain_it_was_started_with() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit test opt-in to this repository's own plugin export.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = entry
            .descriptors()
            .unwrap()
            .first()
            .expect("the test export contains at least one plugin")
            .id
            .clone();
        let card = Card::new(
            NodeId(1),
            path.clone(),
            entry,
            class.clone(),
            "Test plugin".into(),
            None,
        )
        .unwrap();

        // A backend no host answers: the opening refuses on every machine, in
        // the same way a driver that is busy refuses, and no device of this one
        // is touched on the way.
        let mut settings = rack_settings();
        settings.backend = Some("no-such-backend".into());
        settings.input_device = None;
        settings.output_device = None;

        let file = frost::scratch::claim("rack-refused-opening").join("nice-rack-settings.ron");
        let _ = std::fs::remove_file(&file);

        // How a rack starts: the settings file, then the chain restored into the
        // action that was built from them.
        let mut runtime = Runtime::new(settings);
        runtime.restore(vec![card], BTreeMap::new());
        runtime.persistence_path = Some(file.clone());
        settle(&mut runtime);
        mark("the opening refused", &runtime);
        assert!(!runtime.audio_running());
        assert_eq!(runtime.cards.len(), 1, "{}", runtime.message);

        runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
        runtime.tick();
        let (saved, warning) = Settings::load_from(&file);
        assert_eq!(warning, None);
        assert_eq!(
            saved.preferences.plugins.len(),
            1,
            "the refused opening wrote an empty rack over the saved chain: {}",
            runtime.message
        );
        assert_eq!(saved.preferences.plugins[0].class, class);
        assert!(!runtime.busy());

        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !runtime.stopped() {
            runtime.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    /// The control for the case above: the same two plugins, the same devices,
    /// the same rebuilds, with both libraries opened before the devices are
    /// asked for, so no code is loaded while a driver is streaming. If this
    /// passes where the drop-while-running dies, nothing about the plugins is
    /// at fault: it is the act of loading a library into a process whose audio
    /// driver is live that the driver cannot take.
    #[test]
    #[ignore = "opens this machine's real audio devices; needs NICE_RACK_TEST_CLAP"]
    #[allow(unsafe_code)]
    fn two_plugins_opened_before_the_devices_come_up() {
        let first_path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        let second_path = std::env::var_os("NICE_RACK_TEST_CLAP_2")
            .map(PathBuf::from)
            .unwrap_or_else(|| first_path.clone());
        let mut runtime = Runtime::new(rack_settings());
        let cards = [first_path, second_path]
            .into_iter()
            .enumerate()
            .map(|(index, path)| {
                // SAFETY: explicit test opt-in to this repository's own plugin export.
                let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
                let class = entry
                    .descriptors()
                    .unwrap()
                    .first()
                    .expect("the test export contains at least one plugin")
                    .id
                    .clone();
                Card::new(
                    NodeId(2 + index as u64),
                    path,
                    entry,
                    class,
                    format!("Plugin {}", index + 1),
                    None,
                )
                .unwrap()
            })
            .collect();
        mark("both plugins opened, devices not asked for", &runtime);

        runtime.edit(cards);
        settle(&mut runtime);
        mark("two cards applied", &runtime);

        let again = runtime.cards.clone();
        runtime.edit(again);
        settle(&mut runtime);
        mark("chain rebuilt with both cards", &runtime);

        runtime.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !runtime.stopped() {
            runtime.tick();
            assert!(
                Instant::now() < deadline,
                "the devices never came to rest: {}",
                runtime.message
            );
            std::thread::yield_now();
        }
        mark("devices at rest", &runtime);
    }
    /// The device settings of the rack as this machine runs it.
    /// `NICE_RACK_TEST_SETTINGS` names the file and the
    /// `nice-rack-settings.ron` beside the working directory stands in, because
    /// a hand-written default asks for an input channel this machine may have
    /// no default of, and a controller answering "Select an input channel" has
    /// no chain to test at all. `NICE_RACK_TEST_BACKEND` overrides the backend
    /// and drops the saved device names with it, so that host picks its own
    /// defaults. The saved plugin list goes: the drops in these tests are the
    /// only way a card should reach the rack.
    fn rack_settings() -> Settings {
        let mut settings = match std::env::var_os("NICE_RACK_TEST_SETTINGS") {
            Some(file) => Settings::load_from(&PathBuf::from(file)).0,
            None => Settings::load_from(&Settings::path()).0,
        };
        if let Some(backend) = std::env::var_os("NICE_RACK_TEST_BACKEND") {
            settings.backend = Some(backend.to_string_lossy().into_owned());
            settings.input_device = None;
            settings.output_device = None;
        }
        if settings.backend.is_none() {
            // A rack that saved no backend still has to name one the backend
            // rules accept, and on Windows that is ASIO: every other key is
            // refused at resolve there, so naming the system host here would
            // hand these tests a settings file their own code rejects.
            let backend = if cfg!(windows) {
                "asio"
            } else if cfg!(target_os = "macos") {
                "core-audio"
            } else {
                "alsa"
            };
            settings.backend = Some(backend.into());
        }
        settings.preferences.plugins.clear();
        settings
    }
    /// Where the run got to and what the controller said there. A process that
    /// dies inside a third-party driver takes its test report down with it, so
    /// the last line left on the console is the only record of the call that
    /// did it; the elapsed time says which step was slow before it was fatal.
    fn mark(step: &str, runtime: &Runtime) {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let start = START.get_or_init(Instant::now);
        eprintln!(
            "  +{:>6} ms  {step}  |  {}",
            start.elapsed().as_millis(),
            runtime.message
        );
    }
    fn settle(runtime: &mut Runtime) {
        // Generous because a real driver is allowed to take its time: the
        // deadline only says how long the test waits before calling a
        // controller that never comes to rest stuck.
        let deadline = Instant::now() + Duration::from_secs(10);
        while runtime.busy() {
            runtime.tick();
            assert!(
                Instant::now() < deadline,
                "the controller never settled: {}",
                runtime.message
            );
            std::thread::yield_now();
        }
    }
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a repository nice-tuner CLAP export"]
    #[allow(unsafe_code)]
    fn idle_autosave_keeps_cached_state_until_the_plugin_reports_a_change() {
        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP").expect("Set NICE_RACK_TEST_CLAP"),
        );
        // SAFETY: explicit opt-in to this repository's own tuner export.
        let entry = unsafe { Entry::load(&path).unwrap() };
        let card = Card::new(
            NodeId(2),
            path,
            entry,
            "com.nice-tuner.nice-tuner".into(),
            "Tuner".into(),
            None,
        )
        .unwrap();
        let mut runtime = Runtime::new(Settings::default());
        settle(&mut runtime);
        runtime.edit(vec![card]);
        settle(&mut runtime);
        let file = frost::scratch::claim("rack-selective-autosave").join("settings.ron");
        runtime.persistence_path = Some(file.clone());
        runtime.persist(); // new instances are captured once
        assert!(runtime.states.contains_key(&NodeId(2)));
        assert!(
            runtime
                .session
                .as_ref()
                .unwrap()
                .dirty_instances()
                .is_empty()
        );

        // State bytes are opaque to the rack. A recognizable cached value
        // witnesses whether idle saves or document edits ask the plugin again.
        let cached = b"cached state must not be recaptured while clean".to_vec();
        runtime.states.insert(NodeId(2), cached.clone());
        runtime.set_trim(2, false, -3.0);
        runtime.persist_document();
        for _ in 0..3 {
            runtime.persistence.last_attempt = Instant::now() - Duration::from_secs(3);
            runtime.tick();
            assert_eq!(runtime.states[&NodeId(2)], cached);
        }
        assert_eq!(
            Settings::load_from(&file).0.preferences.plugins[0].state,
            Some(cached.clone())
        );
        let mute = runtime
            .session
            .as_mut()
            .unwrap()
            .parameters(NodeId(2))
            .into_iter()
            .find(|p| p.name == "Mute")
            .unwrap();
        runtime
            .session
            .as_mut()
            .unwrap()
            .set_parameter(NodeId(2), mute.id, 1.0)
            .unwrap();
        runtime.persist();
        assert_ne!(runtime.states[&NodeId(2)], cached);
        assert!(
            runtime
                .session
                .as_ref()
                .unwrap()
                .dirty_instances()
                .is_empty()
        );
    }
    #[test]
    fn recovery_retries_are_bounded_and_keep_the_failure_text() {
        let mut runtime = Runtime::new(Settings::default());
        runtime.action = None;
        runtime.retries = 3;
        runtime.recover("Device sample rate changed".into(), None);
        assert!(runtime.action.is_none());
        assert!(runtime.retry.is_none());
        assert_eq!(runtime.message, "Device sample rate changed");
    }
    /// The reason a rack's panel inside a host is worth building at all: an
    /// operator's edit has to reach the session the host saves, and the one
    /// picture of a rack is the promise this crate has always kept — the preset
    /// file, the settings record and a host's state blob are the same words.
    /// Two mouths feeding from one call is the whole design, so the test is
    /// whether the two copies are ever allowed to disagree.
    #[test]
    fn a_hosted_rack_hands_its_caller_the_picture_its_file_would_have_got() {
        let mut rack = Runtime::hosted(Settings::default());
        let heard: Arc<Mutex<Option<String>>> = Arc::default();
        let listener = Arc::clone(&heard);
        rack.host = Some(Arc::new(move |picture: &crate::RackPreferences| {
            *listener.lock().unwrap() = Some(ron::to_string(picture).unwrap_or_default());
        }) as crate::runtime::Document);
        settle(&mut rack);
        // An edit with no plugins in it: a name is the cheapest thing two
        // pictures of a rack can disagree about, and a rack that told its
        // caller only where the cables are would fail here rather than in a
        // session a year from now.
        rack.preset_name = Some("Live set".into());
        rack.persist_document();
        let heard = heard.lock().unwrap().clone().expect("the caller was told");
        assert_eq!(
            heard,
            rack.document_text(),
            "one picture of a rack: what the caller keeps is what the file would hold"
        );
        assert!(
            heard.contains("Live set"),
            "and it is the picture the edit just made, not the one from before it: {heard}"
        );
    }
    /// The same door, seen from the side that keeps it shut. A rack with an
    /// errand standing is mid-way between two pictures of itself — the first
    /// chain is not up, the settings it will run under are not applied — and a
    /// caller that was handed one of those would keep a rack its operator never
    /// saw. The desktop rack's file has always been spared a half picture for
    /// this reason; a host is a caller like any other.
    #[test]
    fn a_rack_still_building_itself_hands_its_caller_no_half_picture() {
        let mut rack = Runtime::hosted(Settings::default());
        let heard: Arc<Mutex<Option<String>>> = Arc::default();
        let listener = Arc::clone(&heard);
        rack.host = Some(Arc::new(move |picture: &crate::RackPreferences| {
            *listener.lock().unwrap() = Some(ron::to_string(picture).unwrap_or_default());
        }) as crate::runtime::Document);
        assert!(
            rack.busy(),
            "a rack born at the bench has one errand standing: its first chain"
        );
        rack.persist_document();
        assert!(
            heard.lock().unwrap().is_none(),
            "and a picture still under construction is not a picture to hand over"
        );
        settle(&mut rack);
        rack.persist_document();
        assert!(
            heard.lock().unwrap().is_some(),
            "once the rack has come to rest, the very same call is heard"
        );
    }
}

#[cfg(test)]
mod card_mode_tests {
    use super::*;
    #[test]
    fn paused_and_bypassed_restore_independently_from_saved_cards() {
        let saved: crate::SavedPlugin = saved_card();
        let mut settings = Settings::default();
        settings.preferences.plugins.push(saved.clone());
        let mut runtime = Runtime::new(settings);
        assert!(runtime.paused(7));
        assert!(runtime.bypassed(7));
        assert!(
            runtime.inverted(7, true) && !runtime.inverted(7, false),
            "and the saved phase comes back on the side the file named, alone"
        );
        runtime.set_bypassed(7, false);
        assert!(runtime.paused(7));
        assert!(!runtime.bypassed(7));
        runtime.set_paused(7, false);
        assert!(!runtime.paused(7));
        let mut before = saved;
        before.paused = false;
        before.bypassed = false;
        let settings = Settings {
            preferences: crate::RackPreferences {
                plugins: vec![before],
                ..Default::default()
            },
            ..Default::default()
        };
        let runtime = Runtime::new(settings);
        assert!(!runtime.paused(7) && !runtime.bypassed(7));
    }
    fn saved_card() -> crate::SavedPlugin {
        crate::SavedPlugin {
            routing: None,
            id: 7,
            stage: 7,
            branch: None,
            span: None,
            width: None,
            path: "/plugins/test.clap".into(),
            class: "test".into(),
            name: "Test".into(),
            state: None,
            editor: None,
            gain_in: 3.0,
            gain_out: -2.0,
            open_in: false,
            open_out: false,
            invert_in: false,
            invert_out: true,
            hot_in: false,
            hot_out: false,
            bypassed: true,
            paused: true,
        }
    }
}

#[cfg(test)]
mod structural_graph_tests {
    use super::*;
    use crate::layout::{Edit, Flow, Placement};
    fn n(id: u64) -> Flow {
        Flow::plugin(id)
    }
    fn s(c: Vec<Flow>) -> Flow {
        Flow::series(c)
    }
    fn p(c: Vec<Flow>) -> Flow {
        Flow::parallel(c)
    }
    fn compile(root: &Flow) -> RackGraph {
        plan_flow(
            root,
            &root
                .ids()
                .into_iter()
                .map(|id| (id, (Channels::Mono, Channels::Mono)))
                .collect(),
            Route {
                input: Channels::Mono,
                output: Channels::Mono,
                ..Route::default()
            },
        )
        .unwrap()
    }
    fn reaches(graph: &RackGraph, from: u64, to: u64) -> bool {
        let mut stack = vec![NodeId(from)];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = stack.pop() {
            if id == NodeId(to) {
                return true;
            }
            if seen.insert(id) {
                stack.extend(
                    graph
                        .connections
                        .iter()
                        .filter(|e| e.from == id)
                        .map(|e| e.to),
                );
            }
        }
        false
    }
    #[test]
    fn independently_nested_branches_do_not_accidentally_mix_at_shared_columns() {
        let root = p(vec![
            s(vec![n(1), p(vec![n(2), n(3)]), n(4)]),
            s(vec![n(5), n(6), n(7)]),
        ]);
        let graph = compile(&root);
        for id in [2, 3, 4] {
            assert!(reaches(&graph, 1, id));
        }
        for a in [1, 2, 3, 4] {
            for b in [5, 6, 7] {
                assert!(!reaches(&graph, a, b));
                assert!(!reaches(&graph, b, a));
            }
        }
        assert!(!reaches(&graph, 2, 3) && !reaches(&graph, 3, 2));
        let order = graph
            .compile()
            .unwrap()
            .order
            .into_iter()
            .filter(|id| matches!(graph.nodes[id], NodeKind::Plugin { .. }))
            .map(|id| id.0)
            .collect::<Vec<_>>();
        assert_eq!(order, vec![1, 2, 3, 4, 5, 6, 7]);
    }
    #[test]
    fn every_edit_still_compiles_to_a_dag_with_each_plugin_called_once() {
        let original = p(vec![s(vec![n(1), n(2), n(3)]), s(vec![n(4), n(5)])]);
        for id in 1..=5 {
            for target in 1..=5 {
                for placement in [
                    Placement::Before,
                    Placement::After,
                    Placement::Above,
                    Placement::Below,
                    Placement::BeforeFork,
                    Placement::AfterFork,
                ] {
                    let edited = original
                        .edit(Edit::Move {
                            id,
                            target,
                            placement,
                        })
                        .unwrap();
                    let graph = compile(&edited);
                    let order = graph.compile().unwrap().order;
                    let called = order
                        .iter()
                        .filter(|id| matches!(graph.nodes[id], NodeKind::Plugin { .. }))
                        .count();
                    assert_eq!(called, 5);
                }
            }
        }
    }
}

#[cfg(test)]
mod structural_audio_test {
    use super::*;
    use crate::layout::Flow;
    use crate::routing::audio::{
        AudioBuffer, PreparedRack, ProcessError, Processor, ProcessorSlot,
    };
    struct Gain(f32);
    impl Processor for Gain {
        fn process(
            &mut self,
            input: &AudioBuffer,
            output: &mut AudioBuffer,
            frames: usize,
        ) -> Result<(), ProcessError> {
            for (src, dst) in input
                .channel(0, frames)
                .iter()
                .zip(output.channel_mut(0, frames))
            {
                *dst = *src * self.0;
            }
            Ok(())
        }
    }
    #[test]
    fn nested_routing_delivers_the_expected_audio_without_cross_branch_leakage() {
        let n = Flow::plugin;
        let p = Flow::parallel;
        let s = Flow::series;
        let root = p(vec![
            s(vec![n(1), p(vec![n(2), n(3)]), n(4)]),
            s(vec![n(5), n(6), n(7)]),
        ]);
        let shapes = root
            .ids()
            .into_iter()
            .map(|id| (id, (Channels::Mono, Channels::Mono)))
            .collect();
        let graph = plan_flow(
            &root,
            &shapes,
            Route {
                input: Channels::Mono,
                output: Channels::Mono,
                ..Route::default()
            },
        )
        .unwrap();
        let processors = root
            .ids()
            .into_iter()
            .map(|id| {
                (
                    NodeId(id),
                    ProcessorSlot {
                        processor: Box::new(Gain(id as f32)),
                        bypassed: false,
                    },
                )
            })
            .collect();
        let mut rack = PreparedRack::prepare(&graph, processors, 16).unwrap();
        let mut output = [0.0; 16];
        rack.process(&[&[1.0; 16]], &mut [&mut [&mut output[..]][..]], 16)
            .unwrap();
        // First branch: 1 * (2 + 3) * 4 = 20; second: 5 * 6 * 7 = 210.
        assert_eq!(output, [230.0; 16]);
    }
}

/// What the plan does with a document whose card asks for the wire feeding it to
/// be folded. The widths decide where a fold is spent, the fold is what pays for
/// it, and the node that follows is the converter the rack's own jacks already
/// use: a stereo pair narrowing to their mean, a mono wire fanning to both lanes.
/// Nothing here needs a plugin on disk, because the arithmetic is about widths.
#[cfg(test)]
mod width_folds {
    use super::*;
    use crate::layout::Flow;
    /// A card standing as it always has: drinking whatever arrives.
    fn card(id: u64) -> Flow {
        Flow::plugin(id)
    }
    /// The same card, asking for the wire to be folded to its own input.
    fn wearing(id: u64) -> Flow {
        Flow::Plugin { id, fold: true }
    }
    fn shapes(cards: &[(u64, Channels, Channels)]) -> BTreeMap<u64, (Channels, Channels)> {
        cards
            .iter()
            .map(|(id, inputs, outputs)| (*id, (*inputs, *outputs)))
            .collect()
    }
    fn plan(
        root: &Flow,
        cards: &[(u64, Channels, Channels)],
        ends: (Channels, Channels),
    ) -> Result<RackGraph, WidthConflict> {
        plan_flow(
            root,
            &shapes(cards),
            Route {
                input: ends.0,
                output: ends.1,
                ..Route::default()
            },
        )
    }
    fn maps(graph: &RackGraph) -> usize {
        graph
            .nodes
            .values()
            .filter(|kind| matches!(kind, NodeKind::ChannelMap { .. }))
            .count()
    }

    /// The arrangement the rack refused for as long as it has had widths: Nice
    /// Gate answers a stereo pair and Nice Echo wants a single channel, so the
    /// wire between them is the whole argument. Two cards, one route, and the
    /// only difference between the refusal and the rack is a word in the file
    /// about the wire arriving at the second card.
    #[test]
    fn a_fold_lets_a_serial_chain_change_width_in_the_middle() {
        let (mono, stereo) = (Channels::Mono, Channels::Stereo);
        let gate = (1, stereo, stereo);
        let echo = (2, mono, mono);
        // The rack's own ends are the two widths these cards already agree on, so
        // every circle in these graphs is the one between the cards.
        let ends = (stereo, mono);
        let plain = Flow::series(vec![card(1), card(2)]);
        assert_eq!(
            plan(&plain, &[gate, echo], ends).err(),
            Some(WidthConflict {
                card: NodeId(2),
                wire: stereo,
                wants: mono,
            }),
            "a chain nobody asked to fold is refused exactly as it always was"
        );
        let folded = Flow::series(vec![card(1), wearing(2)]);
        let graph = plan(&folded, &[gate, echo], ends).expect("the wish is the whole difference");
        assert_eq!(
            junctions(&graph),
            vec![Junction {
                id: NodeId(u64::MAX - 1),
                inputs: stereo,
                outputs: mono,
                from: Some(NodeId(1)),
                to: Some(NodeId(2)),
            }],
            "one fold, standing on the wire between the two cards it was argued over"
        );
        graph.compile().expect("the folded chain is a legal graph");
    }

    /// A fold is standing room rather than a bill: the plan folds a wire that
    /// needs it and leaves one that does not alone, so a card wearing a wish it
    /// has no use for costs the rack nothing — no node, no circle, no sound.
    #[test]
    fn a_fold_nobody_needs_births_no_node_on_the_wire() {
        let mono = Channels::Mono;
        let plain = Flow::series(vec![card(1), card(2)]);
        let folded = Flow::series(vec![card(1), wearing(2)]);
        let cards = [(1, mono, mono), (2, mono, mono)];
        let graph = plan(&folded, &cards, (mono, mono)).expect("nothing here disagrees");
        assert_eq!(
            maps(&graph),
            0,
            "a wish the widths already grant is not a node"
        );
        assert_eq!(
            junctions(&graph),
            junctions(&plan(&plain, &cards, (mono, mono)).unwrap())
        );
    }

    /// A card dropped between two others can put two wires out of agreement at
    /// once — stereo in, mono through, stereo out again — so a fold is a fact
    /// about each arriving wire rather than one allowance per gesture. And the
    /// fold buys nothing for the card behind it: folding the middle card leaves
    /// the third refused by name, which is the difference between a conversion
    /// the document names and a licence to convert anywhere.
    #[test]
    fn a_chain_needing_two_folds_gets_both_and_says_where_they_stand() {
        let (mono, stereo) = (Channels::Mono, Channels::Stereo);
        let cards = [(1, stereo, stereo), (2, mono, mono), (3, stereo, stereo)];
        let both = Flow::series(vec![card(1), wearing(2), wearing(3)]);
        let graph = plan(&both, &cards, (stereo, stereo)).expect("both wires ask, both are folded");
        assert_eq!(
            junctions(&graph),
            vec![
                Junction {
                    id: NodeId(u64::MAX - 1),
                    inputs: stereo,
                    outputs: mono,
                    from: Some(NodeId(1)),
                    to: Some(NodeId(2)),
                },
                Junction {
                    id: NodeId(u64::MAX - 2),
                    inputs: mono,
                    outputs: stereo,
                    from: Some(NodeId(2)),
                    to: Some(NodeId(3)),
                },
            ],
            "one fold on each of the two wires that disagree, in the order the signal meets them"
        );
        graph
            .compile()
            .expect("the twice-folded chain is a legal graph");
        assert_eq!(
            plan(
                &Flow::series(vec![card(1), wearing(2), card(3)]),
                &cards,
                (stereo, stereo)
            )
            .err(),
            Some(WidthConflict {
                card: NodeId(3),
                wire: mono,
                wants: stereo,
            }),
            "the second card's wish is its own"
        );
    }

    /// At the head of a branch the arrangement already folds, because the mixer
    /// lifts every branch to the widest tail before mixing. A card wearing a wish
    /// there is answering a question nobody asked: the graph it compiles to is
    /// the graph the rack wired before it was asked, node for node.
    #[test]
    fn a_fold_at_a_branch_head_is_the_graph_the_rack_already_wired() {
        let (mono, stereo) = (Channels::Mono, Channels::Stereo);
        let cards = [(1, stereo, stereo), (2, mono, mono)];
        let plain = Flow::parallel(vec![card(1), card(2)]);
        let folded = Flow::parallel(vec![card(1), wearing(2)]);
        let graph =
            plan(&folded, &cards, (stereo, stereo)).expect("two branches of any widths mix");
        assert_eq!(
            junctions(&graph),
            junctions(&plan(&plain, &cards, (stereo, stereo)).unwrap()),
            "a fold never doubles a conversion the split was always going to make"
        );
    }

    /// The line the rack answers a folded drop with: the refusal's own sentence,
    /// naming the same card and the same two widths, because what the operator is
    /// being told is the same fact with a different ending. Where several wires had
    /// to fold, the line says how many more there are rather than leave the
    /// operator guessing which cards it means. The names themselves come from the
    /// cards, so this walks the sentence with nobody named; the real names are
    /// pinned by `a_card_dropped_where_the_widths_disagree_is_seated_wearing_a_fold`.
    #[test]
    fn a_fold_is_said_in_the_refusals_own_sentence_with_a_different_ending() {
        let (mono, stereo) = (Channels::Mono, Channels::Stereo);
        let fold = |card: u64, wire: Channels, wants: Channels| WidthConflict {
            card: NodeId(card),
            wire,
            wants,
        };
        assert_eq!(crate::runtime::folded(&[], &[]), "");
        assert_eq!(
            crate::runtime::folded(&[], &[fold(1, stereo, mono)]),
            "This card takes a mono input — the rack folds the stereo wire feeding it"
        );
        assert_eq!(
            crate::runtime::folded(&[], &[fold(1, stereo, mono), fold(2, mono, stereo)]),
            "This card, This card fold the wires feeding them"
        );
        assert_eq!(
            crate::runtime::folded(
                &[],
                &[
                    fold(1, stereo, mono),
                    fold(2, mono, stereo),
                    fold(3, stereo, mono),
                    fold(4, mono, stereo)
                ]
            ),
            "This card, This card, This card and 1 more fold the wires feeding them"
        );
    }
}
