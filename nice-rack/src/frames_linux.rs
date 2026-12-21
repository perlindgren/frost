//! The card windows of a hosted rack, on X11: what [`crate::frames`] is to
//! Windows and [`crate::frames_macos`] to macOS, built on the frame door this
//! platform already has.
//!
//! The standalone opens a card's editor in a frame of its own — a `winit`
//! window when frost's own loop speaks X11, an [`x11::Service`] frame when it
//! does not — and a hosted rack owns no loop to ask. And X11 answers to a
//! stranger arrangement than Win32 or AppKit does: a window of this process
//! cannot be pumped from the panel's thread, because the panel's thread is
//! baseview's window thread, and a second X event loop on that thread would
//! compete with the first for the same connection. So these frames go through
//! [`x11::Service`] — the same loop the standalone uses when frost runs on
//! Wayland: a thread of its own with a connection of its own, pumping every
//! frame, telling the rack over a channel what the window manager did, and
//! filling the editor child into the frame's client at every configure.
//!
//! That channel changes the rhythm, and only the rhythm. On Windows a frame
//! exists the moment `open` answers, because making one is a call; here
//! making one is a conversation, so a click *asks*, and the frame appears a
//! beat or two later out of `service` — which is where every other truth
//! about these windows arrives too: the plugin's news about its view, the
//! loop's word that the operator closed a frame at its title bar, and the
//! resting rectangle worth remembering. A refusal is a late news item for
//! the same reason: `open` can only promise the ask was made, and whatever
//! the loop or the plugin then answers comes back through `service`, in the
//! refusal list the canvas folds into the same fallback the instant doors
//! give — the parameter overlay, and the sentence naming it.
//!
//! What the seat keeps is smaller here than on Windows, because the loop is
//! the one holding the windows: there is no sizing loop to park paints in
//! (X11 hands a drag to the window manager, not to this thread), no child to
//! refill by hand (the loop does it at every configure), no dragging question
//! to ask (the window manager owns the drag, and the frame simply stops
//! sending configure events when the operator lets go — a rectangle that
//! repeats is the end of a drag, stated by the server itself). The ratio,
//! when the plugin insists on one, is published to the window manager at the
//! open exactly as the standalone publishes it — the same hints, seen in
//! `docs/linux-editor-frames.md`.

use crate::EditorGeometry;
use crate::editors::x11;
use crate::routing::NodeId;
use crate::runtime::Runtime;
use nice_clap_host::EditorEvent;
use std::collections::BTreeMap;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

/// One card's window, and the numbers the seating is kept honest against.
struct Seat {
    /// The frame's X11 id, recorded at the seating. The parent handle the
    /// editor hangs from lives with the editor itself (the host keeps it
    /// beside the plugin until the editor is destroyed); what the seat needs
    /// is the window's own name — enough to say in the trace which window
    /// was born and which came down, and enough for a live test to read
    /// its pixels.
    window: u64,
    /// The card's name as the title bar last said it, so a rename at the
    /// canvas travels to the window without one `XStoreName` per frame.
    title: String,
    /// The client size, in physical pixels, as the loop last reported it.
    inner: [u32; 2],
    /// The frame's outer place, as the loop last reported it. `None` until
    /// the window manager has said where the frame stands, which is the one
    /// fact no geometry can be honestly written from.
    outer: Option<[i32; 2]>,
    /// The frame's scale, from the loop. Under XWayland the answer is the
    /// scale XWayland runs the screen at, and it is what turns the pixels
    /// the loop reports into the logical size the document remembers.
    scale: f64,
    /// The frame's rectangle — outer place and client size — as the last
    /// beat saw it, and whether that rest has been written already. A
    /// rectangle that repeats is a frame the operator has let go of, and
    /// only the first beat on which one repeats writes: a drag asks the
    /// document nothing, and the frame coming to rest writes one geometry
    /// for the whole drag, not one per step of it.
    rest: Option<([i32; 2], [u32; 2])>,
    rested: bool,
}

/// The frames a hosted rack owns: at most one per card, exactly as the
/// standalone keeps at most one window per card.
#[derive(Default)]
pub(crate) struct Frames {
    /// The editor loop, once it has answered. It is started by the first
    /// click that wants a frame and lives as long as this rack's panel.
    service: Option<x11::Service>,
    /// The loop's setup, from the first click until it answers.
    starting: Option<x11::Request<x11::Service>>,
    /// The cards an ask is standing for, waiting on the loop to exist.
    wanted: Vec<NodeId>,
    /// Frames the loop has been asked to make, per card, until it says the
    /// window stands. Dropping one of these closes the frame again — even
    /// one the loop builds after the ask was already abandoned — because
    /// every request carries its own cancellation behind it.
    opening: BTreeMap<NodeId, x11::OpenRequest>,
    seats: BTreeMap<NodeId, Seat>,
    /// Cards whose ask came back refused, with the sentence that says why.
    /// Drained by [`Frames::service`] for the canvas, which is the one
    /// allowed to fall back to the parameter overlay.
    refused: Vec<(NodeId, String)>,
}

impl Drop for Frames {
    fn drop(&mut self) {
        // The loop lives for as long as the panel that made it: a rack whose
        // panel came down has no thread left to answer its frames, and the
        // loop's own exit is what takes any window still standing down with
        // the connection it was made on.
        if let Some(service) = &self.service {
            service.quit();
        }
    }
}

impl Frames {
    /// Ask for one card's window. `true` says the ask was made — the frame
    /// itself appears when the loop answers, inside [`Frames::service`], and
    /// a refusal then travels the same way rather than through this return.
    /// `false` is the one instant answer this door can give: no live plugins,
    /// so no editor to seat, and the canvas falls back at once.
    ///
    /// The frame is a top-level of its own and answers to no owner window:
    /// X11 has no owned-window arrangement the way Win32 does, and the loop
    /// that pumps it is not the thread an owner window would live on anyway.
    pub(crate) fn open(&mut self, rack: &mut Runtime, id: NodeId, _scale: f32) -> bool {
        if self.seats.contains_key(&id) || self.opening.contains_key(&id) {
            // The card clicked twice: back and to the front, which is what
            // the same card means on every platform — a click is a question
            // about a window, and the answer is the window.
            if let Some(service) = &self.service {
                service.focus(id);
            }
            return true;
        }
        if rack.session.is_none() {
            return false;
        }
        if self.service.is_none() && self.starting.is_none() {
            self.starting = Some(x11::Service::begin());
        }
        if !self.wanted.contains(&id) && !self.opening.contains_key(&id) {
            // The ask waits behind the loop: a frame cannot be asked of a
            // thread that is still dialling, and the name and geometry worth
            // asking with are read when the ask goes out, not a beat before.
            self.wanted.push(id);
        }
        true
    }

    /// Keep every standing frame true, and say which asks came back refused.
    /// Called on the panel's beat — the hosted rack's only steady heartbeat —
    /// and waiting on nothing: every answer is a channel read or a plugin of
    /// this process.
    ///
    /// The returned pairs are the late half of the refusal contract: a card
    /// whose frame the loop could not make, or whose plugin refused the
    /// embed, with the sentence that says why. The canvas gives those cards
    /// exactly what the instant refusal gets: the parameter overlay and the
    /// message naming the stand-in.
    pub(crate) fn service(&mut self, rack: &mut Runtime, _scale: f32) -> Vec<(NodeId, String)> {
        self.answer_starting(rack);
        self.ask_opening(rack);
        self.answer_opening(rack);
        self.fold_worker_events(rack);
        self.fold_plugin_events(rack);
        self.keep_seats(rack);
        std::mem::take(&mut self.refused)
    }

    /// Take one seat down: the editor closed through the host first — the
    /// plugin told its view came down while it is still reachable — then the
    /// frame. The order is the whole point; the other way leaves a plugin
    /// painting into a dead child until the next CLAP word says otherwise.
    pub(crate) fn close(&mut self, rack: &mut Runtime, id: NodeId) {
        self.wanted.retain(|wanted| *wanted != id);
        // Dropping a standing ask cancels it: a frame the loop builds after
        // this point is closed by the cancellation queued behind the open.
        self.opening.remove(&id);
        if self.seats.remove(&id).is_some() {
            if let Some(session) = rack.session.as_mut() {
                session.close_editor(id);
            }
            if let Some(service) = &self.service {
                service.close(id);
            }
        }
    }

    /// Take every seat down, which is what the panel's death asks: a frame
    /// outlives the panel if nobody closes it, and a frame whose rack has
    /// gone quiet has nothing left to be a window for.
    pub(crate) fn close_all(&mut self, rack: &mut Runtime) {
        for id in self.seats.keys().copied().collect::<Vec<_>>() {
            self.close(rack, id);
        }
    }

    /// Did the loop come up? A loop that cannot start is the one thing that
    /// can still turn a standing ask into a refusal, and every card asked so
    /// far shares that answer.
    fn answer_starting(&mut self, rack: &mut Runtime) {
        if self.service.is_some() {
            return;
        }
        let outcome = self.starting.as_ref().map(x11::Request::poll);
        match outcome {
            Some(Ok(Some(service))) => {
                self.service = Some(service);
                self.starting = None;
            }
            Some(Ok(None)) => {}
            Some(Err(error)) => {
                self.starting = None;
                rack.message = error.clone();
                for id in std::mem::take(&mut self.wanted) {
                    self.refused.push((id, error.clone()));
                }
            }
            None => {}
        }
    }

    /// Send every standing ask to the loop — now that the loop exists — with
    /// the card's name and remembered place read at this moment, so a rename
    /// that happened while the loop was dialling is in the title bar the
    /// window is born with.
    fn ask_opening(&mut self, rack: &mut Runtime) {
        let service = match &self.service {
            Some(service) => service,
            None => return,
        };
        for id in std::mem::take(&mut self.wanted) {
            if self.seats.contains_key(&id) || self.opening.contains_key(&id) {
                continue;
            }
            let Some(card) = rack.cards.iter().find(|card| card.id == id) else {
                continue; // the card went away while the loop was dialling
            };
            let name = card.name.clone();
            let saved = rack.editor_geometry.get(&id).copied();
            self.opening.insert(
                id,
                service.begin_open(id, &name, saved.and_then(|g| g.position)),
            );
        }
    }

    /// Fold the loop's answers about frames it was asked to make: a window
    /// that stands gets its editor seated and the frame shown; a refusal —
    /// the loop dying, the plugin saying no to the embed — is said to the
    /// canvas, and a frame built for an editor that never came is closed
    /// again, because it has no reason to be seen at all.
    fn answer_opening(&mut self, rack: &mut Runtime) {
        let ids: Vec<NodeId> = self.opening.keys().copied().collect();
        for id in ids {
            let opened = match self.opening.get_mut(&id) {
                Some(pending) => match pending.poll() {
                    Ok(Some(opened)) => opened,
                    Ok(None) => continue, // still asked; this beat asks nothing again
                    Err(error) => {
                        self.opening.remove(&id);
                        self.refused.push((id, error));
                        continue;
                    }
                },
                None => continue,
            };
            self.opening.remove(&id);
            let name = rack
                .cards
                .iter()
                .find(|card| card.id == id)
                .map_or_else(|| "That card".to_string(), |card| card.name.clone());
            let saved = rack.editor_geometry.get(&id).copied();
            let scale = opened.scale_factor;
            // The remembered size is logical where a size is logical, and
            // the frame is asked in physical pixels — the same conversion
            // the standalone's X11 frames make, and the two never cross.
            let asked = saved.map(|geometry| {
                let size = LogicalSize::new(geometry.size[0], geometry.size[1]).to_physical(scale);
                [size.width, size.height]
            });
            // The Xid the panel parents into, read before the parent handle
            // moves into the session: it is the one fact about a framed card
            // no later question recovers, and the trace exists for exactly
            // such recovery.
            let window = match opened.parent.window_handle().ok().map(|h| h.as_raw()) {
                Some(RawWindowHandle::Xlib(handle)) => handle.window,
                _ => 0,
            };
            let seated = match &mut rack.session {
                Some(session) => session.open_editor(id, opened.parent, asked, scale),
                None => Err("this rack has no live plugins".to_string()),
            };
            match seated {
                Ok((size, resizable)) => {
                    let Some(service) = &self.service else {
                        continue; // the loop went away mid-answer
                    };
                    service.resizable(id, resizable);
                    if resizable {
                        // The same once-at-open question the Windows frames
                        // put — what shape does the plugin insist on — with
                        // the answer handed to the window manager instead of
                        // a sizing loop of ours (see `x11::Service::aspect`).
                        let shape = match &mut rack.session {
                            Some(session) => session.editor_shape(id),
                            None => None,
                        };
                        let aspect = shape.as_ref().and_then(|shape| {
                            shape.aspect.or_else(|| {
                                // A probed ratio is a quotient; state it
                                // over a thousandth so the pair stays well
                                // inside the WM's integer arithmetic.
                                shape
                                    .ratio
                                    .map(|ratio| [(ratio * 1000.0).round().max(1.0) as u32, 1000])
                            })
                        });
                        let minimum = shape.as_ref().and_then(|shape| shape.minimum).map(
                            |[width, height]| {
                                let floor: PhysicalSize<f64> =
                                    LogicalSize::new(f64::from(width), f64::from(height))
                                        .to_physical(scale);
                                [floor.width as i32, floor.height as i32]
                            },
                        );
                        service.aspect(
                            id,
                            aspect.map(|[width, height]| (width as i32, height as i32)),
                            minimum,
                        );
                    }
                    service.resize(id, size);
                    service.visible(id, true);
                    if window != 0 {
                        crate::editors::trace_open(&format!(
                            "[editor] {name} framed at {window:#x}"
                        ));
                    }
                    self.seats.insert(
                        id,
                        Seat {
                            window,
                            title: name.clone(),
                            inner: size,
                            outer: opened.outer,
                            scale,
                            rest: None,
                            rested: false,
                        },
                    );
                    rack.message = format!("{name} — its own window");
                }
                Err(error) => {
                    // The frame was made for this editor and for nothing
                    // else; with no editor it has no reason to be seen.
                    if let Some(service) = &self.service {
                        service.close(id);
                    }
                    self.refused.push((id, error));
                }
            }
        }
    }

    /// Fold what the loop saw happen to a standing frame: a client that
    /// changed is a client the plugin is told about, and an answer that
    /// differs is a frame the loop is asked to refit; a place that moved is
    /// a place remembered at the next rest; a close request takes the whole
    /// seat down, the editor before the window.
    fn fold_worker_events(&mut self, rack: &mut Runtime) {
        let events = match &self.service {
            Some(service) => service.drain_events(),
            None => return,
        };
        let mut remembered = false;
        for event in events {
            match event {
                x11::WorkerEvent::Resized { id, size, scale } => {
                    // A frame that answered the door before its editor did
                    // has no seat to fold into: the window is the loop's,
                    // and the seating will catch up with the next report.
                    let Some(seat) = self.seats.get_mut(&id) else {
                        continue;
                    };
                    seat.inner = size;
                    seat.scale = scale;
                    // On X11 the rack's size translation is the identity
                    // (`api_dimensions`), so the session's answer is the
                    // whole conversation: an adjustment comes straight back
                    // as a resize request.
                    let mut adjusted = None;
                    if let Some(session) = &mut rack.session {
                        match session.resize_editor(id, size) {
                            Ok(answer) if answer != size => adjusted = Some(answer),
                            Ok(_) => {}
                            Err(error) => rack.message = error,
                        }
                    }
                    if let (Some(size), Some(service)) = (adjusted, &self.service) {
                        service.resize(id, size);
                    }
                }
                x11::WorkerEvent::Moved {
                    id,
                    position,
                    scale,
                } => {
                    if let Some(seat) = self.seats.get_mut(&id) {
                        seat.outer = Some(position);
                        seat.scale = scale;
                    }
                }
                x11::WorkerEvent::CloseRequested { id } => {
                    // The operator's own word, from the title bar: the
                    // rectangle it died at is written while the seat is
                    // still here to say it, the editor goes through the
                    // host, and only then does the frame come down.
                    if self.remember(rack, id) {
                        remembered = true;
                    }
                    if let Some(seat) = self.seats.get(&id)
                        && seat.window != 0
                    {
                        crate::editors::trace_open(&format!(
                            "[editor] the framed card's window {:#x} came down",
                            seat.window
                        ));
                    }
                    if let Some(session) = &mut rack.session {
                        session.close_editor(id);
                    }
                    if let Some(service) = &self.service {
                        service.close(id);
                    }
                    self.seats.remove(&id);
                }
            }
        }
        if remembered {
            rack.persist_document();
        }
    }

    /// Fold the plugin's own news about its view, because this module owns
    /// the frames: a plugin asking for a size is the frame being resized
    /// from the inside, and the loop fills the child into whatever the new
    /// client comes to; a plugin closing its view takes the frame with it.
    fn fold_plugin_events(&mut self, rack: &mut Runtime) {
        let events = rack
            .session
            .as_ref()
            .map(|session| session.editor_events())
            .unwrap_or_default();
        let mut plugin_closed = Vec::new();
        for (id, event) in events {
            match event {
                EditorEvent::Resize(width, height) => {
                    if self.seats.contains_key(&id)
                        && let Some(service) = &self.service
                    {
                        service.resize(id, [width, height]);
                    }
                }
                EditorEvent::Closed => plugin_closed.push(id),
                // Show and Hide are asks about the view's visibility; a
                // frame's visibility belongs to the operator, from its own
                // title bar, so the ask leaves the frame standing by.
                EditorEvent::Show | EditorEvent::Hide => {}
            }
        }
        for id in plugin_closed {
            self.close(rack, id);
        }
    }

    /// The standing frames' steady upkeep: cards and editors that went away
    /// take their seats with them, renames travel to title bars, and a frame
    /// that has come to rest has its rectangle written — once, at the rest.
    fn keep_seats(&mut self, rack: &mut Runtime) {
        let mut remembered = false;
        for id in self.seats.keys().copied().collect::<Vec<_>>() {
            let Some(seat) = self.seats.get_mut(&id) else {
                continue;
            };
            let seated = rack.cards.iter().any(|card| card.id == id);
            let hosted = rack
                .session
                .as_ref()
                .is_some_and(|session| session.has_editor(id));
            if !seated || !hosted {
                self.close(rack, id);
                continue;
            }
            if let Some(card) = rack.cards.iter().find(|card| card.id == id)
                && card.name != seat.title
                && let Some(service) = &self.service
            {
                service.title(id, &card.name);
                seat.title.clone_from(&card.name);
            }
            // A frame whose rectangle repeats has stopped moving: the window
            // manager owns a user's drag outright, and its last configure
            // arrives when the button lets go. The first beat to see the
            // repeat writes; the beats after it see what was written.
            let rectangle = seat.outer.map(|outer| (outer, seat.inner));
            if rectangle != seat.rest || rectangle.is_none() {
                seat.rest = rectangle;
                seat.rested = false;
                continue;
            }
            if seat.rested {
                continue;
            }
            seat.rested = true;
            if self.remember(rack, id) {
                remembered = true;
            }
        }
        if remembered {
            rack.persist_document();
        }
    }

    /// Write one seat's resting rectangle into the document. True when the
    /// write changed what the document said, so the caller persists only
    /// when a seat actually told it something.
    fn remember(&mut self, rack: &mut Runtime, id: NodeId) -> bool {
        let Some(seat) = self.seats.get(&id) else {
            return false;
        };
        let [width, height] = seat.inner;
        if width == 0 || height == 0 {
            return false;
        }
        let logical = PhysicalSize::new(width, height).to_logical::<u32>(seat.scale.max(0.1));
        let geometry = EditorGeometry {
            position: seat.outer,
            size: [logical.width, logical.height],
        };
        if rack.editor_geometry.get(&id) == Some(&geometry) {
            return false;
        }
        rack.editor_geometry.insert(id, geometry);
        true
    }
}

#[cfg(test)]
impl Frames {
    /// The X11 id of a standing frame, for a test that reads its pixels.
    pub(crate) fn frame_xid(&self, id: NodeId) -> Option<u64> {
        self.seats
            .get(&id)
            .filter(|seat| seat.window != 0)
            .map(|seat| seat.window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Card;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// The door this module exists for, proven on a real X server: a rack
    /// standing in a host clicks a card, and the card comes back a window
    /// of its own that paints. Under Xwayland this is the whole reason the
    /// hosted frame door could not just be the Windows door — the frame is
    /// made by a thread other than the panel's, and seated across that
    /// seam — and the paint assertion is the same one the nested-rack
    /// editor test makes: a window that was never drawn shows Mesa's solid
    /// purple, and a drawn panel does not.
    ///
    /// `NICE_RACK_TEST_CLAP` names the plugin export to put on the card,
    /// and every refusal the loop or the plugin answers fails the test with
    /// its own words, because the refusal is the thing an operator would
    /// otherwise only ever see as a parameter overlay appearing for no
    /// stated reason.
    #[test]
    #[allow(unsafe_code)]
    #[ignore = "opens a real window on this machine's X server"]
    fn a_hosted_card_comes_back_a_window_that_paints() {
        assert!(
            std::env::var_os("NICE_RACK_TEST_X11").is_some(),
            "Set NICE_RACK_TEST_X11=1 to run against this machine's X server"
        );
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
        let card = Card::new(NodeId(1), path, entry, class, "Framed rack".into(), None).unwrap();
        // A hosted rack: no devices opened, the caller is the transport, and
        // the chain still comes up on a tick. The test is the caller.
        let mut rack = Runtime::hosted(crate::Settings {
            sample_rate: Some(48_000.0),
            ..Default::default()
        });
        let settle = |rack: &mut Runtime| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while rack.busy() {
                rack.tick();
                assert!(
                    Instant::now() < deadline,
                    "the controller never settled: {}",
                    rack.message
                );
                std::thread::yield_now();
            }
        };
        settle(&mut rack);
        assert!(
            rack.wear(None, vec![card], BTreeMap::new()),
            "{}",
            rack.message
        );
        settle(&mut rack);
        assert!(rack.session.is_some(), "the chain is up: {}", rack.message);

        // The click, and then the beats: the frame appears out of `service`
        // when the loop says the window stands, and a refusal comes back
        // with the loop's or the plugin's own words.
        let mut frames = Frames::default();
        assert!(
            frames.open(&mut rack, NodeId(1), 1.0),
            "the door opens the ask while plugins stand"
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        let xid = loop {
            if let Some((id, why)) = frames.service(&mut rack, 1.0).into_iter().next() {
                panic!(
                    "the framed card {id:?} was refused: {why} — {}",
                    rack.message
                );
            }
            if let Some(xid) = frames.frame_xid(NodeId(1)) {
                break xid;
            }
            assert!(
                Instant::now() < deadline,
                "the framed card never came to: {}",
                rack.message
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        println!("the framed card stands in window {xid:#x}");

        // The same pixel proof the nested editor test makes, asked of this
        // frame's children: some child mapped, sized, and holding more than
        // one colour — the colour count is what tells a painted panel from
        // the uniform nothing of an untouched buffer.
        let x11 = x11_dl::xlib::Xlib::open().unwrap();
        // SAFETY: a private connection of this test, against windows this
        // test keeps alive; every out-param is a live local throughout.
        let (painted, samples) = unsafe {
            let display = (x11.XOpenDisplay)(std::ptr::null());
            assert!(!display.is_null(), "no X server on $DISPLAY");
            let mut samples: Vec<String> = Vec::new();
            let mut painted = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            while !painted && Instant::now() < deadline {
                let mut root: x11_dl::xlib::Window = 0;
                let mut parent: x11_dl::xlib::Window = 0;
                let mut kids: *mut x11_dl::xlib::Window = std::ptr::null_mut();
                let mut n_kids: u32 = 0;
                assert_ne!(
                    (x11.XQueryTree)(display, xid, &mut root, &mut parent, &mut kids, &mut n_kids),
                    0,
                    "the frame has no place in the tree"
                );
                let children = if kids.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(kids, n_kids as usize)
                };
                samples.clear();
                for child in children {
                    let mut attrs: x11_dl::xlib::XWindowAttributes = std::mem::zeroed();
                    (x11.XGetWindowAttributes)(display, *child, std::ptr::addr_of_mut!(attrs));
                    if attrs.map_state != x11_dl::xlib::IsViewable
                        || attrs.width < 8
                        || attrs.height < 8
                    {
                        samples.push(format!(
                            "child {child:#x}: {}x{} map {}",
                            attrs.width, attrs.height, attrs.map_state
                        ));
                        continue;
                    }
                    let side = 24u32;
                    let img = (x11.XGetImage)(
                        display,
                        *child,
                        (attrs.width as u32 / 2).saturating_sub(side / 2) as i32,
                        (attrs.height as u32 / 2).saturating_sub(side / 2) as i32,
                        side,
                        side,
                        !0,
                        x11_dl::xlib::ZPixmap,
                    );
                    if img.is_null() {
                        samples.push(format!("child {child:#x}: no pixels"));
                        continue;
                    }
                    let mut colors = std::collections::HashSet::new();
                    for y in 0..side {
                        for x in 0..side {
                            colors.insert((x11.XGetPixel)(img, x as i32, y as i32) & 0xff_ffff);
                        }
                    }
                    (x11.XFree)(img as *mut _);
                    samples.push(format!(
                        "child {child:#x}: {}x{} {} distinct colour(s)",
                        attrs.width,
                        attrs.height,
                        colors.len()
                    ));
                    if colors.len() > 1 {
                        painted = true;
                    }
                }
                if !kids.is_null() {
                    (x11.XFree)(kids as *mut _);
                }
                if !painted {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            (x11.XCloseDisplay)(display);
            (painted, samples)
        };
        for line in &samples {
            println!("the framed card shows: {line}");
        }

        // The seat comes down the way every platform says it must: the
        // editor through the host, then the frame — and the frame's death
        // is said to the trace, as its birth was.
        frames.close(&mut rack, NodeId(1));
        assert!(
            !rack
                .session
                .as_ref()
                .is_some_and(|session| session.has_editor(NodeId(1))),
            "the editor was closed through the host"
        );
        drop(frames);
        rack.stop_line();
        assert!(
            painted,
            "the framed card's panel never painted: {:?}",
            samples.first()
        );
    }
}
