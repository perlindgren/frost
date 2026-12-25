//! The ward: a measurement lens held up to one live card.
//!
//! Surg mode aims a [`nice_surg::Tone`] at a chosen card's mouth, taps
//! that card's own output with a whole-period [`nice_surg::Probe`], and
//! reads back the response the instance is actually giving at every stop
//! of a plan — the frequency sweep, the level ladder, the distortion
//! figures the fuzz witnesses speak in, and a click's flight through the
//! box. The instruments themselves live in `nice-surg`; this module is
//! the state machine that walks a plan on the audio thread without ever
//! waking the allocator, and the fixed table of atomic results the ward
//! panel reads every frame — the same road the wire meters ride.
//!
//! The lens is attached to every prepared chain (the [`Audition`] answers
//! `false` for a disarmed ward, one relaxed load per node per block) and
//! armed later by a click: [`Ward::arm`]. It survives chain rebuilds the
//! way the wire table does — one object, re-attached by `tick` whenever a
//! new chain forms — and a chain rebuilt at a *new* rate retires the
//! session rather than let it close periods of the wrong clock, which
//! would be a wrong number that looked right.
//!
//! What the lens never measures: a bypassed or paused card (the engine
//! never calls it for those — measuring the dry wire would report the
//! routing, not the effect), a silent fundamental (the ratios over
//! silence are NaN and the panel draws `—`, because a zero there is a
//! number that was never earned), and nothing at all once a plan is read:
//! finishing lowers the lens itself, so the card hears its own wires
//! again the block after its last step, unasked.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use nice_rack_engine::NodeId;
use nice_rack_engine::audio::{AudioBuffer, Audition};
use nice_surg::{Impulse, Probe, Tone, distortion, plan};

/// The number of harmonics every reading carries, fundamental first:
/// six is the band where a squared-off note keeps its story and a fuzz
/// witness has something to disagree with.
pub const ORDERS: usize = 6;
/// Whole periods each window averages. Sixteen pins a response reading
/// to well under a tenth of a decibel on anything a rack hosts, and
/// stays short enough that a sweep finishes inside a held breath per
/// stop at the top of the band.
pub const WINDOW_PERIODS: usize = 16;
/// Periods a card plays the new tone before the window opens: filters
/// flush, couplings charge, bias warms to where the new note sits. The
/// settling hears no blame and keeps no record — it is the price of
/// measuring a box that remembers.
pub const SETTLE_PERIODS: usize = 4;
/// Frames spent chasing the click; a plugin that has not answered a
/// full-scale click by then has answered none.
pub const IMPULSE_BUDGET: usize = 8192;
/// Samples of the response kept after the click's crossing: enough of
/// the shape to see ringing, short enough that catching it is one block's
/// work.
pub const IMPULSE_RECORD: usize = 512;
/// The click's crossing: a quarter of full scale, far above the dither
/// floors of anything hosted and impossible to mistake for program
/// material at the click's own moment.
pub const CLICK_THRESHOLD: f64 = 0.25;
/// The largest plan the ward offers: 24 stops by 5 rungs. Every result
/// slot exists from the first frame, so the panel reads a table of
/// atomics and the audio thread writes it with no lock and no allocation,
/// ever.
pub const MAX_STOPS: usize = 24;
pub const MAX_RUNGS: usize = 5;

/// No card wears this number: card ids start at 1 and count up, so the
/// sentinel above every of them is the honest idle.
const OFF: u64 = u64::MAX;

/// Where the lens stands. The discriminants are what the status atomic
/// carries; the panel maps them to words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum State {
    /// Disarmed or never armed.
    Idle = 0,
    /// Playing the settle of a sweep step.
    Settling = 1,
    /// Accumulating a sweep step's window.
    Measuring = 2,
    /// Chasing the click.
    Clicking = 3,
    /// The whole plan is read; the table is final and the lens lowered
    /// until the next arm.
    Done = 4,
}

/// The measurement program: all of it chips the ward panel offers.
/// `stops` and `rungs` are within [`MAX_STOPS`]/[`MAX_RUNGS`] by the
/// panel's construction, checked again at arm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Program {
    pub from_hz: f64,
    pub to_hz: f64,
    pub stops: usize,
    /// The level ladder: `rungs` crests climbing from `from_db` to
    /// `to_db`, dBFS. One rung at one level is `from_db == to_db`.
    pub from_db: f64,
    pub to_db: f64,
    pub rungs: usize,
    /// Whether the sweep ends with the click's flight.
    pub latency: bool,
}

impl Default for Program {
    /// The sweep a player means: sixty hertz to twelve kilohertz in
    /// twelve steps, three rungs of ladder from a whisper to a hot
    /// line, and the click at the end.
    fn default() -> Self {
        Self {
            from_hz: 60.0,
            to_hz: 12_000.0,
            stops: 12,
            from_db: -48.0,
            to_db: -6.0,
            rungs: 3,
            latency: true,
        }
    }
}

/// One finished step, as the panel draws it. A silent fundamental leaves
/// [`Step::gain_db`] NaN and the panel draws `—`: a starved box reads as
/// starved, not as pristine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// The frequency the plan's stop actually sounds — the rounded,
    /// whole-period one the probe closes, which the panel shows rather
    /// than the asked hertz.
    pub measured_hz: f64,
    /// The card's level at this note, dB relative to the crest the lens
    /// fed: 0 is unity, −6 is half.
    pub gain_db: f64,
    /// Distortion over the fundamental: total, odd-only, even-only, as
    /// plain ratios (0.02 = two hundredths).
    pub thd: f64,
    pub odd: f64,
    pub even: f64,
}

/// One cell of the result table, published in place: `done` is written
/// last, so a reader who sees it can trust every number beside it.
struct Slot {
    done: AtomicBool,
    measured_hz: AtomicU64,
    gain_db: AtomicU64,
    thd: AtomicU64,
    odd: AtomicU64,
    even: AtomicU64,
}

impl Slot {
    fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            measured_hz: AtomicU64::new(0),
            gain_db: AtomicU64::new(0),
            thd: AtomicU64::new(0),
            odd: AtomicU64::new(0),
            even: AtomicU64::new(0),
        }
    }
}

/// The instruments and the step they stand on. Audio-thread state,
/// behind the same lock that hands the session out at arm; the panel
/// never takes this lock while a chain runs — it reads the slots and the
/// status atomics, and locks only for the two words beside it (`program`
/// and `latency`), which no block ever holds.
struct Session {
    rate: f64,
    program: Program,
    /// The plan's stops at this session's rate, each a closed period.
    stops: Vec<nice_surg::Stop>,
    /// The ladder's crests, dBFS made linear.
    ladder: Vec<f64>,
    /// One probe per stop: a window is coherent only under the period it
    /// was built for, and retuning a probe between stops would be
    /// rebuilding its tables inside the block path.
    probes: Vec<Probe>,
    tone: Tone,
    /// Reused by the walk so no block allocates: the scratch the tone is
    /// written into once and copied to every channel, and the per-step
    /// harmonic reading.
    scratch: Vec<f32>,
    amps: [f64; ORDERS],
    phases: [f64; ORDERS],
    rung: usize,
    stop: usize,
    /// Frames left of this step's settle.
    settle_left: usize,
    state: State,
    /// The click's catcher, and the chase's two counters.
    tap: Impulse,
    clicked: bool,
    click_left: usize,
}

impl Session {
    /// Retune the instruments to the step `(rung, stop)` stands on and
    /// open the settle. Allocation: none.
    fn start_step(&mut self) {
        let stop = self.stops[self.stop];
        self.tone
            .retune(self.rate, stop.frequency, self.ladder[self.rung]);
        self.probes[self.stop].reset();
        self.settle_left = SETTLE_PERIODS * stop.period;
        self.state = State::Settling;
    }

    /// After a published step: the next stop, the next rung, the click,
    /// or read.
    fn advance(&mut self) {
        self.stop += 1;
        if self.stop == self.stops.len() {
            self.stop = 0;
            self.rung += 1;
        }
        if self.rung < self.ladder.len() {
            self.start_step();
            return;
        }
        if self.program.latency {
            self.state = State::Clicking;
            self.clicked = false;
            self.click_left = IMPULSE_BUDGET;
            self.tap.reset();
            return;
        }
        self.state = State::Done;
    }
}

/// The ward's state, shared between the rack (which arms it and
/// re-attaches it) and every prepared chain it is attached to (which
/// feeds and taps it on the audio thread).
pub struct Ward {
    /// The card under the lens, or [`OFF`]. Read by the engine's walk
    /// for every Plugin node of every block: it must stay a single
    /// relaxed load, and it does.
    target: AtomicU64,
    /// `State` as a number: what the walk's next call will do, and what
    /// the progress line says.
    state: AtomicU64,
    progress: AtomicU64,
    total_steps: AtomicU64,
    /// The click's flight, in samples, once caught.
    latency: Mutex<Option<u64>>,
    /// Set when a chain rebuilt at a rate a running session cannot close
    /// periods under; the panel says so rather than going quiet.
    retired: AtomicBool,
    slots: Vec<Slot>,
    session: Mutex<Option<Session>>,
}

impl Default for Ward {
    fn default() -> Self {
        Self::new()
    }
}

impl Ward {
    /// A disarmed ward: the whole result table standing empty for its
    /// first aim.
    pub fn new() -> Self {
        Self {
            target: AtomicU64::new(OFF),
            state: AtomicU64::new(State::Idle as u64),
            progress: AtomicU64::new(0),
            total_steps: AtomicU64::new(0),
            latency: Mutex::new(None),
            retired: AtomicBool::new(false),
            slots: (0..MAX_STOPS * MAX_RUNGS).map(|_| Slot::new()).collect(),
            session: Mutex::new(None),
        }
    }

    /// Aim the lens at `card` and start `program` at `rate`. Allocation
    /// happens here, on the caller's thread: the plan's stops, one probe
    /// per stop, the scratch. Every block from now on is measurement.
    ///
    /// Arming over a running session re-aims it — a re-run is just an
    /// arm — and arming a ward whose chain has not opened yet is legal:
    /// the tone waits for the first block like every other card.
    pub fn arm(&self, card: NodeId, program: Program, rate: f64) -> Result<(), String> {
        if program.stops == 0 || program.stops > MAX_STOPS {
            return Err(format!(
                "a sweep takes 1..{MAX_STOPS} stops; asked for {}",
                program.stops
            ));
        }
        if program.rungs == 0 || program.rungs > MAX_RUNGS {
            return Err(format!(
                "a ladder takes 1..{MAX_RUNGS} rungs; asked for {}",
                program.rungs
            ));
        }
        if !(program.from_hz > 0.0 && program.from_hz <= program.to_hz) {
            return Err(format!(
                "{:.0} Hz to {:.0} Hz is not a sweep",
                program.from_hz, program.to_hz
            ));
        }
        if program.to_hz >= rate / 2.0 {
            return Err(format!(
                "{:.0} Hz is at or past the Nyquist of {:.0} Hz",
                program.to_hz,
                rate / 2.0
            ));
        }
        let stops = plan::stops(rate, program.from_hz, program.to_hz, program.stops);
        let ladder = plan::levels(program.from_db, program.to_db, program.rungs);
        let probes = stops
            .iter()
            .map(|stop| Probe::at(stop.period, ORDERS, WINDOW_PERIODS))
            .collect();
        let mut session = Session {
            rate,
            program,
            stops,
            ladder,
            probes,
            tone: Tone::new(rate, 100.0, 1.0), // re-tuned at the first step below
            scratch: vec![0.0; crate::runtime::BLOCK],
            amps: [0.0; ORDERS],
            phases: [0.0; ORDERS],
            rung: 0,
            stop: 0,
            settle_left: 0,
            state: State::Idle,
            tap: Impulse::new(CLICK_THRESHOLD, IMPULSE_RECORD),
            clicked: false,
            click_left: 0,
        };
        session.start_step();
        let initial = session.state;
        let total = program.stops * program.rungs + usize::from(program.latency);
        for slot in &self.slots {
            slot.done.store(false, Ordering::Relaxed);
        }
        *self.latency.lock().unwrap() = None;
        *self.session.lock().unwrap() = Some(session);
        // The session first, then the state it says, then the target:
        // a published target would otherwise let the walk ask a ward
        // whose instruments are not yet in place.
        self.set_state(initial);
        self.retired.store(false, Ordering::Relaxed);
        self.progress.store(0, Ordering::Relaxed);
        self.total_steps.store(total as u64, Ordering::Relaxed);
        self.target.store(card.0, Ordering::Release);
        Ok(())
    }

    /// Lower the lens. The card hears its own wires again from the next
    /// block; the last program's table stays readable until the next arm.
    pub fn disarm(&self) {
        self.target.store(OFF, Ordering::Release);
        self.set_state(State::Idle);
        *self.session.lock().unwrap() = None;
    }

    /// The card under the lens, if any — including a finished program
    /// whose lens is lowered but whose result belongs to that card.
    pub fn target(&self) -> Option<NodeId> {
        let id = self.target.load(Ordering::Relaxed);
        (id != OFF).then_some(NodeId(id))
    }

    pub fn state(&self) -> State {
        match self.state.load(Ordering::Relaxed) {
            1 => State::Settling,
            2 => State::Measuring,
            3 => State::Clicking,
            4 => State::Done,
            _ => State::Idle,
        }
    }

    /// Steps read and steps promised, for the progress line.
    pub fn progress(&self) -> (u64, u64) {
        (
            self.progress.load(Ordering::Relaxed),
            self.total_steps.load(Ordering::Relaxed),
        )
    }

    /// The click's flight, in samples, once caught.
    pub fn latency(&self) -> Option<u64> {
        *self.latency.lock().unwrap()
    }

    /// The program the current (or last) session is reading.
    pub fn program(&self) -> Option<Program> {
        self.session.lock().unwrap().as_ref().map(|s| s.program)
    }

    /// Every step of every rung, in panel order — the whole table in one
    /// lock-free walk. `None` is a step not yet read or a slot the
    /// current plan does not fill.
    pub fn table(&self) -> Vec<Option<Step>> {
        (0..self.slots.len()).map(|i| self.step_at(i)).collect()
    }

    /// The `rung`'s row's `stop`'s reading, once published.
    pub fn step(&self, rung: usize, stop: usize) -> Option<Step> {
        rung.checked_mul(MAX_STOPS)?
            .checked_add(stop)
            .and_then(|i| self.step_at(i))
    }

    fn step_at(&self, index: usize) -> Option<Step> {
        let slot = self.slots.get(index)?;
        if !slot.done.load(Ordering::Acquire) {
            return None;
        }
        Some(Step {
            measured_hz: f64::from_bits(slot.measured_hz.load(Ordering::Relaxed)),
            gain_db: f64::from_bits(slot.gain_db.load(Ordering::Relaxed)),
            thd: f64::from_bits(slot.thd.load(Ordering::Relaxed)),
            odd: f64::from_bits(slot.odd.load(Ordering::Relaxed)),
            even: f64::from_bits(slot.even.load(Ordering::Relaxed)),
        })
    }

    fn set_state(&self, state: State) {
        self.state.store(state as u64, Ordering::Relaxed);
    }

    /// What every chain build asks of a live ward, at the rate the new
    /// chain was built at: a session that closes periods of a different
    /// clock cannot keep measuring, so it retires — lens lowered, table
    /// kept, reason standing for the panel to say out loud.
    pub fn rebase(&self, rate: f64) {
        let stale = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| (s.rate - rate).abs() > 0.5);
        if stale {
            self.target.store(OFF, Ordering::Release);
            self.set_state(State::Idle);
            *self.session.lock().unwrap() = None;
            self.retired.store(true, Ordering::Relaxed);
        }
    }

    /// Whether the last chain rebuild retired a running session for
    /// crossing rates. The panel reads and acknowledges; the note is
    /// said once, not worn.
    pub fn retired(&self) -> bool {
        self.retired.load(Ordering::Relaxed)
    }

    pub fn acknowledge_retired(&self) {
        self.retired.store(false, Ordering::Relaxed);
    }
}

impl Audition for Ward {
    fn watching(&self, id: NodeId) -> bool {
        // The idle answer the engine pays for every Plugin node of every
        // block: two relaxed loads and a compare.
        self.target.load(Ordering::Relaxed) == id.0
            && self.state.load(Ordering::Relaxed) != State::Done as u64
    }

    fn feed(&self, input: &mut AudioBuffer, frames: usize) {
        let mut guard = self.session.lock().unwrap();
        let Some(session) = guard.as_mut() else {
            return;
        };
        if frames > session.scratch.len() {
            // The chain asked for more blocks' worth than the scratch —
            // silence, rather than a tone that overran and lied. Live
            // chains are prepared at exactly the scratch's width.
            for channel in input.channel_slices_mut(frames) {
                channel.fill(0.0);
            }
            return;
        }
        match session.state {
            State::Settling | State::Measuring => {
                let scratch = &mut session.scratch[..frames];
                session.tone.fill(scratch);
                for channel in input.channel_slices_mut(frames) {
                    channel.copy_from_slice(scratch);
                }
            }
            State::Clicking => {
                // One sample of full scale at the chase's first frame,
                // silence after it.
                let click = if session.clicked { 0.0 } else { 1.0 };
                session.clicked = true;
                let scratch = &mut session.scratch[..frames];
                scratch.fill(0.0);
                scratch[0] = click;
                for channel in input.channel_slices_mut(frames) {
                    channel.copy_from_slice(scratch);
                }
            }
            _ => {
                for channel in input.channel_slices_mut(frames) {
                    channel.fill(0.0);
                }
            }
        }
    }

    fn tap(&self, output: &AudioBuffer, frames: usize) {
        let mut guard = self.session.lock().unwrap();
        let Some(session) = guard.as_mut() else {
            return;
        };
        let mut finished = false;
        match session.state {
            State::Settling => {
                session.settle_left -= frames.min(session.settle_left);
                if session.settle_left == 0 {
                    session.state = State::Measuring;
                    self.set_state(State::Measuring);
                }
            }
            State::Measuring => {
                let stop = session.stop;
                session.probes[stop].push_block(output.channel(0, frames));
                if !session.probes[stop].ready() {
                    return;
                }
                // The step's window is full: read, publish, advance.
                let rung = session.rung;
                let watched =
                    session.probes[stop].read_into(&mut session.amps, &mut session.phases);
                // Ratios over the *watched* orders only: a high stop's
                // probe watches fewer harmonics than the array holds,
                // and the tail still carries the last stop's numbers.
                let (thd, odd, even) = distortion(&session.amps[..watched]);
                let fundamental = session.amps[0];
                let fed = session.ladder[rung];
                let gain_db = if fundamental > 0.0 {
                    20.0 * (fundamental / fed).log10()
                } else {
                    f64::NAN
                };
                let slot = &self.slots[rung * MAX_STOPS + stop];
                let hz = session.stops[stop].frequency;
                slot.measured_hz.store(hz.to_bits(), Ordering::Relaxed);
                slot.gain_db.store(gain_db.to_bits(), Ordering::Relaxed);
                slot.thd.store(thd.to_bits(), Ordering::Relaxed);
                slot.odd.store(odd.to_bits(), Ordering::Relaxed);
                slot.even.store(even.to_bits(), Ordering::Relaxed);
                slot.done.store(true, Ordering::Release);
                self.progress.fetch_add(1, Ordering::Relaxed);
                session.advance();
                finished = session.state == State::Done;
                if finished {
                    self.set_state(State::Done);
                }
            }
            State::Clicking => {
                session.tap.push_block(output.channel(0, frames));
                session.click_left -= frames.min(session.click_left);
                if let Some(delay) = session.tap.delay() {
                    *self.latency.lock().unwrap() = Some(delay as u64);
                }
                if session.tap.complete() || session.click_left == 0 {
                    self.progress.fetch_add(1, Ordering::Relaxed);
                    finished = true;
                }
            }
            _ => {}
        }
        if finished {
            // Read and lowered: the lens leaves the node's mouth by
            // state, not by dropping its instruments — the allocator
            // sleeps through the walk, so `disarm` and the next `arm`
            // do the freeing on a thread that may.
            session.state = State::Done;
            self.set_state(State::Done);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nice_rack_engine::audio::{PreparedRack, Processor, ProcessorSlot};
    use nice_rack_engine::{Channels, NodeId, NodeKind, RackGraph};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    const RATE: f64 = 48_000.0;
    const CARD: NodeId = NodeId(7);

    /// `out = k · in`, the honesty the witnesses steer by: whatever the
    /// ward reads through this card is what the ward fed it.
    struct Gain(f32);
    impl Processor for Gain {
        fn process(
            &mut self,
            input: &AudioBuffer,
            output: &mut AudioBuffer,
            frames: usize,
        ) -> Result<(), nice_rack_engine::audio::ProcessError> {
            for channel in 0..input.channels() {
                let source = input.channel(channel, frames);
                for (sample, out) in source.iter().zip(output.channel_mut(channel, frames)) {
                    *out = self.0 * sample;
                }
            }
            Ok(())
        }
    }

    /// Silent for its first `warm` frames, then `0.5 · in`: a box that
    /// remembers. A lens that believed its first window would read the
    /// warm-up; the settle must have spent it before the window opens.
    struct Warm {
        left: AtomicU64,
    }
    impl Processor for Warm {
        fn process(
            &mut self,
            input: &AudioBuffer,
            output: &mut AudioBuffer,
            frames: usize,
        ) -> Result<(), nice_rack_engine::audio::ProcessError> {
            let left = self.left.load(Ordering::Relaxed);
            for channel in 0..input.channels() {
                let source = input.channel(channel, frames);
                let out = output.channel_mut(channel, frames);
                for i in 0..frames {
                    let k = if (i as u64) < left { 0.0 } else { 0.5 };
                    out[i] = k * source[i];
                }
            }
            self.left
                .store(left.saturating_sub(frames as u64), Ordering::Relaxed);
            Ok(())
        }
    }

    /// `out[i] = in[i − delay]`, announced with the latency a host is
    /// told: the click's flight through this card is exactly `delay`.
    struct Delayed {
        delay: usize,
        history: Vec<f32>,
    }
    impl Processor for Delayed {
        fn latency_samples(&self) -> usize {
            self.delay
        }
        fn process(
            &mut self,
            input: &AudioBuffer,
            output: &mut AudioBuffer,
            frames: usize,
        ) -> Result<(), nice_rack_engine::audio::ProcessError> {
            for sample in input.channel(0, frames) {
                self.history.push(*sample);
            }
            let total = self.history.len();
            let out = output.channel_mut(0, frames);
            for (i, out) in out.iter_mut().enumerate() {
                let at = total - frames + i;
                *out = if at >= self.delay {
                    self.history[at - self.delay]
                } else {
                    0.0
                };
            }
            Ok(())
        }
    }

    /// A card between the jacks, the lens attached, and the first block
    /// ready to be driven.
    fn chain(processor: impl Processor + 'static) -> (PreparedRack, Arc<Ward>) {
        let mut graph = RackGraph::default();
        graph
            .nodes
            .insert(NodeId(0), NodeKind::Input(Channels::Mono));
        graph.nodes.insert(
            CARD,
            NodeKind::Plugin {
                inputs: Channels::Mono,
                outputs: Channels::Mono,
            },
        );
        graph
            .nodes
            .insert(NodeId(1), NodeKind::Output(Channels::Mono));
        graph.connections.extend([
            nice_rack_engine::Connection {
                from: NodeId(0),
                to: CARD,
            },
            nice_rack_engine::Connection {
                from: CARD,
                to: NodeId(1),
            },
        ]);
        let mut processors = BTreeMap::new();
        processors.insert(
            CARD,
            ProcessorSlot {
                processor: Box::new(processor),
                bypassed: false,
            },
        );
        let mut rack = PreparedRack::prepare(&graph, processors, crate::runtime::BLOCK)
            .expect("a card wired between the jacks prepares");
        let ward = Arc::new(Ward::new());
        rack.attach_audition(ward.clone());
        (rack, ward)
    }

    /// Drive one whole block of silence through the chain: the IN jack
    /// carries nothing, which is the point — every sample the watched
    /// card hears after that is the ward's own.
    fn drive(rack: &mut PreparedRack) {
        let mut input = vec![0.0f32; crate::runtime::BLOCK];
        let mut out = vec![0.0f32; crate::runtime::BLOCK];
        let mut group: [&mut [f32]; 1] = [&mut out];
        let mut outputs: [&mut [&mut [f32]]; 1] = [&mut group];
        rack.process(&[&mut input[..]], &mut outputs, crate::runtime::BLOCK)
            .expect("a block of the chain runs");
    }

    /// Drive blocks until the ward reads its plan or `blocks` are spent,
    /// returning how many it took.
    fn until(ward: &Ward, blocks: usize, rack: &mut PreparedRack) -> usize {
        for n in 1..=blocks {
            drive(rack);
            if ward.state() == State::Done {
                return n;
            }
        }
        blocks
    }

    #[test]
    fn a_card_that_is_exactly_half_reads_six_decibels_down_at_every_stop() {
        let (mut rack, ward) = chain(Gain(0.5));
        ward.arm(
            CARD,
            Program {
                from_hz: 60.0,
                to_hz: 12_000.0,
                stops: 6,
                from_db: -48.0,
                to_db: -6.0,
                rungs: 2,
                latency: false,
            },
            RATE,
        )
        .expect("a default-sized plan arms at 48 k");
        let blocks = until(&ward, 100_000, &mut rack);
        assert_eq!(ward.state(), State::Done, "{blocks} blocks were not enough");
        assert_eq!(ward.progress(), (12, 12));
        for rung in 0..2 {
            for stop in 0..6 {
                let step = ward
                    .step(rung, stop)
                    .expect("every step of the plan is published");
                assert!(
                    (step.gain_db + 6.0043).abs() < 0.05,
                    "rung {rung} stop {stop} read {:.3} dB of a half",
                    step.gain_db
                );
                assert!(step.thd < 1e-4, "a half invented thd {}", step.thd);
                assert!(step.odd < 1e-4, "a half invented odds {}", step.odd);
                assert!(step.even < 1e-4, "a half invented evens {}", step.even);
                assert!(step.measured_hz > 50.0 && step.measured_hz < 13_000.0);
            }
        }
    }

    #[test]
    fn the_settle_spends_the_warm_up_and_the_window_blames_it_for_nothing() {
        // Silent for its first 1600 frames — half the settle of the
        // lowest stop, and longer than the window would survive with no
        // settle at all — then a half. Every reading, including the
        // first, must still say −6 dB: the settle is why the ward asks
        // a card to play before it asks what it sounds like.
        let (mut rack, ward) = chain(Warm {
            left: AtomicU64::new(1_600),
        });
        ward.arm(
            CARD,
            Program {
                from_hz: 60.0,
                to_hz: 1_000.0,
                stops: 2,
                rungs: 1,
                from_db: -12.0,
                to_db: -12.0,
                latency: false,
            },
            RATE,
        )
        .unwrap();
        until(&ward, 200_000, &mut rack);
        assert_eq!(ward.state(), State::Done);
        for stop in 0..2 {
            let step = ward.step(0, stop).expect("both stops are read");
            assert!(
                (step.gain_db + 6.0043).abs() < 0.05,
                "stop {stop} believed the warm-up: {:.3} dB",
                step.gain_db
            );
        }
    }

    #[test]
    fn the_click_is_caught_at_the_flight_the_card_promised() {
        let (mut rack, ward) = chain(Delayed {
            delay: 137,
            history: Vec::new(),
        });
        ward.arm(
            CARD,
            Program {
                stops: 1,
                from_hz: 500.0,
                to_hz: 500.0,
                rungs: 1,
                from_db: -20.0,
                to_db: -20.0,
                latency: true,
            },
            RATE,
        )
        .unwrap();
        until(&ward, 100_000, &mut rack);
        assert_eq!(ward.state(), State::Done);
        assert_eq!(ward.latency(), Some(137));
        // And a card that is exactly unity at one stop says so.
        let step = ward.step(0, 0).expect("the single stop is read");
        assert!(
            (step.gain_db - 0.0).abs() < 0.05,
            "unity read {}",
            step.gain_db
        );
    }

    #[test]
    fn the_lens_blinks_for_no_other_card() {
        // An idle ward answers false for every id, an armed one for its
        // card only — and a read program lowers itself the same way,
        // without being disarmed: the last step's card goes back to its
        // own wires unasked.
        let ward = Ward::new();
        assert!(!ward.watching(CARD));
        let program = Program {
            stops: 1,
            from_hz: 500.0,
            to_hz: 500.0,
            rungs: 1,
            from_db: 0.0,
            to_db: 0.0,
            latency: false,
        };
        ward.arm(CARD, program, RATE).unwrap();
        assert!(ward.watching(CARD));
        assert!(!ward.watching(NodeId(8)));
        let (mut rack, ward) = chain(Gain(1.0));
        ward.arm(CARD, program, RATE).unwrap();
        until(&ward, 100_000, &mut rack);
        assert_eq!(ward.state(), State::Done);
        assert!(!ward.watching(CARD), "a read ward still has the lens up");
        // ...and the card's numbers stay readable to the last frame.
        let step = ward.step(0, 0).expect("the stop is read");
        assert!(step.gain_db.abs() < 0.05, "unity read {}", step.gain_db);
    }

    // The claim that this walk never wakes the allocator is not measured
    // from inside nice-rack — the crate's own tests already carry
    // nice-plug's `assert_process_allocs` global allocator, and a second
    // allocator cannot join one. It is enforced live instead: a hosted
    // rack's every `process` crosses that assertion, so a ward that
    // allocated inside `feed` or `tap` turns the rack's own plugin test
    // red on the spot. The instruments' side of the claim — reset,
    // retune and `read_into` allocating nothing — is witnessed where the
    // counting allocator is king, in `nice-surg`.

    #[test]
    fn a_ladder_and_a_program_are_checked_before_the_first_note() {
        let ward = Ward::new();
        assert!(
            ward.arm(
                CARD,
                Program {
                    stops: 0,
                    ..Default::default()
                },
                RATE
            )
            .is_err()
        );
        assert!(
            ward.arm(
                CARD,
                Program {
                    rungs: 9,
                    ..Default::default()
                },
                RATE
            )
            .is_err()
        );
        assert!(
            ward.arm(
                CARD,
                Program {
                    to_hz: 30_000.0,
                    ..Default::default()
                },
                RATE,
            )
            .is_err(),
            "past Nyquist must refuse, not panic the plan"
        );
        assert!(!ward.watching(CARD), "a refused plan arms nothing");
    }

    #[test]
    fn a_chain_rebuilt_at_a_new_rate_retires_the_session_saying_why() {
        let ward = Ward::new();
        ward.arm(CARD, Program::default(), 48_000.0).unwrap();
        ward.rebase(48_000.0);
        assert!(ward.watching(CARD), "a same-rate rebuild changes nothing");
        ward.rebase(96_000.0);
        assert!(!ward.watching(CARD), "the wrong clock must lower the lens");
        assert_eq!(ward.state(), State::Idle);
        assert!(ward.retired(), "and the reason must stand for the panel");
        ward.acknowledge_retired();
        assert!(!ward.retired());
    }

    #[test]
    fn the_full_band_sweep_reads_end_to_end_at_every_rate_edge() {
        // The ward's top chip: 20 Hz to 20 kHz. The top stop quantises
        // to 16 kHz at 48 k (a period of two would be Nyquist itself),
        // and the bottom one takes a long period at the bottom — the
        // whole program must arm, run, and read without tripping a
        // single instrument's refuse. This is the shape that once
        // panicked the live ward at its first retune.
        let (mut rack, ward) = chain(Gain(0.5));
        ward.arm(
            CARD,
            Program {
                from_hz: 20.0,
                to_hz: 20_000.0,
                stops: 12,
                from_db: -48.0,
                to_db: -6.0,
                rungs: 3,
                latency: true,
            },
            RATE,
        )
        .expect("the full band arms");
        until(&ward, 300_000, &mut rack);
        assert_eq!(ward.state(), State::Done);
        assert_eq!(ward.progress(), (37, 37));
        let top = ward.step(0, 11).expect("the top stop is read");
        assert_eq!(top.measured_hz, 16_000.0, "the plan closes at 16 k");
        assert!(
            (top.gain_db + 6.0043).abs() < 0.05,
            "the top stop read {}",
            top.gain_db
        );
    }
}
