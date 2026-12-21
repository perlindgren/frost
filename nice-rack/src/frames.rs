//! The card windows of a hosted rack: what [`crate::editors::Windows`] is to
//! the standalone, for the rack that is drawn inside somebody else's window.
//!
//! The standalone opens a card's editor in a `winit` frame of its own, because
//! it owns a `winit` loop to ask. A hosted rack owns no loop — the host pumps
//! the thread the panel is drawn on — so these frames are plain window-manager
//! windows, made through [`rack_window_input`]'s doors: titled with the card's
//! name, moveable, resizable, closable, owned by the host's own top-level
//! window so they minimise with the picture they belong to. The editor inside
//! a frame is the same embed the standalone performs, and the same duties keep
//! it true: the frame fills with the editor as it is resized (the window
//! procedure, in `rack-window-input`, at every `WM_SIZE`), and everything the
//! frame's operator can do to it happens inside the window manager's modal
//! drag loop — on the very thread this panel is drawn on — so while that loop
//! runs the seat parks the editor's paint (the pump's forced frames would be
//! painted by the drag) and asks the plugin and the document nothing at all.
//! When the drag lets go, one beat settles the frame against the plugin's own
//! `adjust_size`, snaps to the answer, and remembers the rectangle under the
//! card — the geometry the standalone has always kept, so a frame stands
//! where the operator left it the next time it is asked for.

use crate::EditorGeometry;
use crate::routing::NodeId;
use crate::runtime::Runtime;
use nice_clap_host::EditorEvent;
use rack_window_input::FrameWindow;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One card's window, and the numbers the seating is kept honest against.
struct Seat {
    /// The frame, said as a window. The same Arc the host keeps beside the
    /// editor until the editor is destroyed, so a seat cannot let its frame
    /// go from under an editor still sitting in it.
    window: Arc<FrameWindow>,
    /// The card's name as the title bar last said it, so a rename at the
    /// canvas travels to the window without one window-manager call per frame.
    title: String,
    /// The client size, in pixels, last settled with the plugin. A frame
    /// merely repainting or moving is not a resize, and the plugin is asked
    /// about a size only when this no longer matches the client at rest.
    settled: Option<(u32, u32)>,
    /// The frame's rectangle — outer place and client size, in pixels — as
    /// the last beat saw it. A rectangle that repeats is a frame the
    /// operator has let go of, and only the first beat on which one repeats
    /// settles and remembers: a drag asks the plugin nothing and writes the
    /// document not at all, and the frame coming to rest writes one geometry
    /// for the whole drag, not one per step of it.
    rest: Option<((i32, i32), (u32, u32))>,
    /// Whether the rectangle now standing at rest has been settled and
    /// remembered already.
    rested: bool,
    /// The client size as of the last beat, telling a frame whose editor
    /// wants a paint right now — a sizing drag, whose client chases the
    /// border — from one that wants none: a title-bar drag moves a content
    /// that stands still, and its forced paints belong nowhere but inside
    /// the drag loop they would take the thread from.
    last_client: Option<(u32, u32)>,
    /// Whether this seat's editor child stands paint-parked, and so whose
    /// mark the next beat lifts.
    parked: bool,
}

/// The frames a hosted rack owns: at most one per card, exactly as the
/// standalone keeps at most one window per card.
#[derive(Default)]
pub(crate) struct Frames {
    seats: BTreeMap<NodeId, Seat>,
}

impl Frames {
    /// Whether any card's window stands. Its only caller is the Windows
    /// frame test, so it is compiled nowhere else.
    #[cfg(all(test, windows))]
    pub(crate) fn standing(&self) -> bool {
        !self.seats.is_empty()
    }

    /// Open one card's window and seat its editor in it — or, if the window
    /// already stands, bring it back and to the front, which is what the same
    /// card clicked twice means. True when the card has a window now; false
    /// when it could not be given one — no live plugins, a plugin that
    /// refuses the embed, a platform with no frame doors — which is the
    /// canvas's cue to fall back to the parameter overlay, the answer that
    /// asks no window of anyone.
    pub(crate) fn open(
        &mut self,
        rack: &mut Runtime,
        id: NodeId,
        scale: f32,
        owner: isize,
    ) -> bool {
        if let Some(seat) = self.seats.get(&id) {
            // `SW_SHOW` first: a frame the operator closed from its title bar
            // is hiding for the moment its seat comes due, and this click
            // arrived before that moment — the window comes back, and the
            // seat stays.
            rack_window_input::show_frame(seat.window.hwnd);
            rack_window_input::raise_frame(seat.window.hwnd);
            return true;
        }
        if rack.session.is_none() {
            return false;
        }
        let name = rack
            .cards
            .iter()
            .find(|card| card.id == id)
            .map(|card| card.name.clone())
            .unwrap_or_else(|| "That card".to_string());
        let scale = scale.max(0.1);
        let to_px = |logical: u32| ((logical as f32 * scale).round() as u32).max(1);
        let saved = rack.editor_geometry.get(&id).copied();
        // The size asked of the plugin is its own units — logical — and the
        // frame is told its client in pixels: what `EditorGeometry` says is
        // physical where it names a place and logical where it names a size,
        // and the two conversions never cross.
        let position = saved.and_then(|geometry| geometry.position);
        let seed = saved.map_or([640, 480], |geometry| geometry.size);
        // Made unseen: the plugin's answer about its shape arrives with the
        // editor, and a frame shown before that answer is a frame that
        // visibly resizes itself on its way to being seen.
        let Some(hwnd) = rack_window_input::open_frame(
            &name,
            position,
            (to_px(seed[0]), to_px(seed[1])),
            owner,
            false,
        ) else {
            return false;
        };
        // The Arc travels with the editor — `open_editor` keeps the parent
        // beside the plugin until the editor is destroyed — and stands for
        // the frame on the embed's side of the CLAP door.
        let window = Arc::new(FrameWindow::new(hwnd));
        let opened = match rack.session.as_mut() {
            Some(session) => session.open_editor(
                id,
                Arc::clone(&window),
                saved.map(|geometry| geometry.size),
                f64::from(scale),
            ),
            None => Err("this rack has no live plugins".to_string()),
        };
        match opened {
            Ok((size, _resizable)) => {
                // The frame's client is the editor's shape: what the plugin
                // accepted at the door — the size it was handed, or its own
                // report when it was handed none — in pixels.
                let want = saved.map_or(size, |geometry| geometry.size);
                rack_window_input::fit_frame_client(hwnd, (to_px(want[0]), to_px(want[1])));
                rack_window_input::show_frame(hwnd);
                // The beat law, stamped at the attach: this frame's host —
                // the editor's own paint pump, started with the seat —
                // delivers the next frame, so the panel must not also keep
                // baseview's 15 ms redraw timer alive. Unmarked, both clocks
                // run and the panel paints at the sum of them: a rack nested
                // in one of these frames reported its 60 Hz display as 117.
                // A non-baseview editor is unnamed here, unstamped, and kept
                // on the full pump, exactly as a third-party panel is.
                if let Some(child) = rack_window_input::plugin_child(&*window) {
                    nice_common::frame::host_paces(child);
                }
                self.seats.insert(
                    id,
                    Seat {
                        window,
                        title: name.clone(),
                        settled: None,
                        rest: None,
                        rested: false,
                        last_client: None,
                        parked: false,
                    },
                );
                rack.message = format!("{name} — its own window");
                true
            }
            Err(_) => {
                // The frame was made for this editor and for nothing else;
                // with no editor it has no reason to be seen at all.
                rack_window_input::close_frame(hwnd);
                false
            }
        }
    }

    /// Keep every standing frame true: follow the plugin's own news about its
    /// view, park the editor's paint while a title-bar drag holds the frame,
    /// notice windows the operator closed from the title bar, carry card
    /// renames into title bars, and — once a drag has ended and the frame has
    /// stopped moving — settle its shape with the plugin and remember where
    /// it came to rest. Called on the panel's beat — the hosted rack's only
    /// steady heartbeat — and waiting on nothing: every answer is a
    /// window-manager query about a window of this thread or a plugin of this
    /// process.
    ///
    /// The returned refusals are the Linux contract — a frame made by a call
    /// cannot fail later — and this door's answer is therefore always empty:
    /// a frame that could not be made said so at `open`, at once.
    pub(crate) fn service(&mut self, rack: &mut Runtime, scale: f32) -> Vec<(NodeId, String)> {
        if self.seats.is_empty() {
            return Vec::new();
        }
        let scale = scale.max(0.1);
        let to_px = |logical: u32| ((logical as f32 * scale).round() as u32).max(1);
        let to_logical = |px: u32| ((px as f32 / scale).round() as u32).max(1);
        // The plugin's news first, because it is a request about a size and
        // this module owns frames: a plugin asking for a size is the frame
        // being resized from the inside, and the window's own procedure fills
        // the editor into whatever the new client is.
        let events = rack
            .session
            .as_ref()
            .map(|session| session.editor_events())
            .unwrap_or_default();
        let mut plugin_closed = Vec::new();
        for (id, event) in events {
            match event {
                EditorEvent::Resize(width, height) => {
                    if let Some(seat) = self.seats.get(&id) {
                        rack_window_input::fit_frame_client(
                            seat.window.hwnd,
                            (to_px(width), to_px(height)),
                        );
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
            // The plugin closed its own view: the seat comes down, and the
            // frame with it — a bare frame around no editor is not a window
            // this rack has a reason to keep.
            self.close(rack, id);
        }
        let mut remembered = false;
        for id in self.seats.keys().copied().collect::<Vec<_>>() {
            let Some(seat) = self.seats.get_mut(&id) else {
                continue;
            };
            let hwnd = seat.window.hwnd;
            // Four ways a seat comes due: the window is gone, the window is
            // hidden (the operator closed it from its title bar — the frame's
            // procedure hides rather than destroys, precisely so that this
            // beat, and not a window message, is where the editor is closed
            // through the plugin), the card is gone, or the instance behind
            // the editor is gone. Every one takes the whole seat down, in the
            // order that leaves nothing pointing at what has already gone.
            let standing = rack_window_input::frame_lives(hwnd);
            let visible = rack_window_input::frame_visible(hwnd);
            let seated = rack.cards.iter().any(|card| card.id == id);
            let hosted = rack
                .session
                .as_ref()
                .is_some_and(|session| session.has_editor(id));
            if !standing || !visible || !seated || !hosted {
                self.close(rack, id);
                continue;
            }
            // A card renamed at the canvas is renamed in the title bar.
            if let Some(card) = rack.cards.iter().find(|card| card.id == id)
                && card.name != seat.title
            {
                rack_window_input::frame_says(hwnd, &card.name);
                seat.title.clone_from(&card.name);
            }
            // The mark is a fact about a window, never a promise: a plugin
            // can rebuild its child window under the old stamping, and the
            // panel asks the mark afresh every frame — so the beat that
            // owns this frame's paint stamps the child that exists now,
            // whenever it finds one standing unmarked.
            if let Some(child) = rack_window_input::plugin_child(&*seat.window)
                && !nice_common::frame::host_paced(child)
            {
                nice_common::frame::host_paces(child);
            }
            let client = rack_window_input::frame_client(hwnd);
            let place = rack_window_input::frame_place(hwnd).map(|outer| (outer.0, outer.1));
            // The paint pump exists for a host loop that has stopped paying
            // attention to the editor's window; a drag loop is the opposite
            // — it is paying attention, and that is what it is spending the
            // thread on. A move carries an editor whose content stands
            // still, and a paint forced into that modal loop makes the drag
            // pay for the whole repaint, present included: moving a card
            // window is what taught this. So a beat that finds a move
            // holding the frame parks the editor's paint, and lifts the
            // mark the moment the frame is let go — or the moment its client
            // starts moving anyway, which says a resize wants its paints
            // back. A sizing drag parks nothing ever: its client chases the
            // border, and the editor follows live or shows black.
            let moving = rack_window_input::frame_moving(hwnd);
            if moving && client == seat.last_client && !seat.parked {
                if let Some(child) = rack_window_input::plugin_child(&*seat.window) {
                    nice_common::frame::park_paint(child);
                    seat.parked = true;
                }
            } else if seat.parked && (!moving || client != seat.last_client) {
                if let Some(child) = rack_window_input::plugin_child(&*seat.window) {
                    nice_common::frame::unpark_paint(child);
                }
                seat.parked = false;
            }
            seat.last_client = client;
            // The plugin is asked for a shape, and the document for a
            // rectangle, only from a frame that is not being held and has
            // now stopped moving: a drag keeps this very thread inside the
            // window manager's modal loop, and a `resize_editor` or a
            // document write made from inside that loop is a plugin call and
            // a host call competing with the drag for the thread — per step
            // of a resize, which is what made these frames crawl before.
            let rectangle = place.zip(client);
            if rack_window_input::frame_dragging(hwnd) {
                seat.rest = rectangle;
                seat.rested = false;
                continue;
            }
            if rectangle != seat.rest || rectangle.is_none() {
                seat.rest = rectangle;
                seat.rested = false;
                continue;
            }
            if seat.rested {
                continue;
            }
            seat.rested = true;
            let (Some(place), Some(client)) = (place, client) else {
                continue;
            };
            // At rest, once per rest: the plugin's own `adjust_size` (inside
            // `resize_editor`) answers what shape this size may be, and an
            // answer that is not the dragged size is snapped to — the
            // standalone's settle, at the end of the drag rather than in the
            // middle of it.
            if Some(client) != seat.settled {
                let logical = (to_logical(client.0), to_logical(client.1));
                if let Some(session) = rack.session.as_mut()
                    && let Ok(size) = session.resize_editor(id, [logical.0, logical.1])
                {
                    let want = (to_px(size[0]), to_px(size[1]));
                    if want != client {
                        rack_window_input::fit_frame_client(hwnd, want);
                    }
                    seat.settled = Some(want);
                }
            }
            // And the rectangle is remembered here and nowhere else: one
            // write per drag, at the end of it, the size the frame now
            // stands at — the snapped size if it was snapped, so the
            // remembered geometry and the live client are one number.
            let client = seat.settled.unwrap_or(client);
            let geometry = EditorGeometry {
                position: Some([place.0, place.1]),
                size: [to_logical(client.0), to_logical(client.1)],
            };
            if rack.editor_geometry.get(&id) != Some(&geometry) {
                rack.editor_geometry.insert(id, geometry);
                remembered = true;
            }
        }
        if remembered {
            rack.persist_document();
        }
        Vec::new()
    }

    /// Take one seat down: the editor closed through the host first — the
    /// plugin told its view came down while it is still reachable — then the
    /// frame. The order is the whole point; the other way leaves a plugin
    /// painting into a dead child until the next CLAP word says otherwise.
    pub(crate) fn close(&mut self, rack: &mut Runtime, id: NodeId) {
        if let Some(seat) = self.seats.remove(&id) {
            if let Some(session) = rack.session.as_mut() {
                session.close_editor(id);
            }
            rack_window_input::close_frame(seat.window.hwnd);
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
}

#[cfg(all(test, windows))]
mod tests {
    use super::Frames;
    use crate::EditorGeometry;
    use crate::Settings;
    use crate::routing::NodeId;
    use crate::runtime::{Card, Runtime};

    /// The frame story against a real plugin: a card's window is made for it
    /// (off every screen, so the test never steals anyone's desktop), the
    /// plugin's own editor window is found seated inside it, the geometry of
    /// a frame at rest is remembered the way the standalone remembers it, and
    /// closing the seat takes editor and frame down together. Run explicitly,
    /// like every test that loads a built export.
    #[test]
    #[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository nice-tuner CLAP export (Windows)"]
    #[allow(unsafe_code)]
    fn a_card_gets_a_window_of_its_own_and_comes_down_with_it() {
        use nice_clap_host::{Binding, LiveSession};
        use nice_rack_engine::{Channels, Connection, NodeId as EngineId, NodeKind, RackGraph};
        use std::collections::BTreeMap;
        use std::path::PathBuf;
        use std::sync::Arc;

        let path = PathBuf::from(
            std::env::var_os("NICE_RACK_TEST_CLAP")
                .expect("Set NICE_RACK_TEST_CLAP to this repository's built nice-tuner export"),
        );
        // SAFETY: this opt-in, `#[ignore]`d test loads the file the person
        // running it pointed at, restricted to this repository's own exports.
        let entry = unsafe { nice_clap_host::Entry::load(&path).unwrap() };
        let class = "com.nice-tuner.nice-tuner";
        let card = Card::new(
            EngineId(1),
            path.clone(),
            entry.clone(),
            class.into(),
            "Nice Tuner".into(),
            None,
        )
        .unwrap();

        // One tuner wired mono, exactly as the tuner's other tests wire it,
        // so the session owns an instance for the card's id — which is all a
        // frame needs from the rack to hold an editor.
        let graph = RackGraph {
            nodes: [
                (EngineId(0), NodeKind::Input(Channels::Mono)),
                (
                    EngineId(1),
                    NodeKind::Plugin {
                        inputs: Channels::Mono,
                        outputs: Channels::Mono,
                    },
                ),
                (EngineId(2), NodeKind::Output(Channels::Mono)),
            ]
            .into(),
            connections: [
                Connection {
                    from: EngineId(0),
                    to: EngineId(1),
                },
                Connection {
                    from: EngineId(1),
                    to: EngineId(2),
                },
            ]
            .into(),
            ..RackGraph::default()
        };
        let bindings: BTreeMap<_, _> = [(
            EngineId(1),
            Binding {
                class: class.into(),
                entry,
            },
        )]
        .into();
        let (session, _audio) =
            LiveSession::prepare(&graph, &bindings, 48000.0, 256, &BTreeMap::new()).unwrap();
        let mut runtime = Runtime::new(Settings::default());
        runtime.cards.push(card);
        runtime.session = Some(session);
        // A place far off every screen, so the frame the test makes is never
        // on anybody's desktop; and a size, so the saved-size door of
        // `open_editor` is exercised alongside the frame.
        runtime.editor_geometry.insert(
            NodeId(1),
            EditorGeometry {
                position: Some([-32000, -32000]),
                size: [500, 360],
            },
        );

        let mut frames = Frames::default();
        assert!(frames.open(&mut runtime, NodeId(1), 1.0, 0));
        let hwnd = frames.seats[&NodeId(1)].window.hwnd;
        rack_window_input::pump_queue(300);
        runtime.session.as_mut().unwrap().service().ok();
        rack_window_input::pump_queue(200);
        assert!(rack_window_input::frame_lives(hwnd));
        // The editor is seated *in the frame*: the plugin's own baseview
        // window is among this frame's children, which is the whole claim of
        // a hosted card having a window of its own.
        let seat_window = Arc::clone(&frames.seats[&NodeId(1)].window);
        let child = rack_window_input::plugin_child(&*seat_window)
            .expect("the plugin's editor window sits inside the frame");
        assert!(rack_window_input::frame_lives(child));
        // The beat law is stamped: the editor's child carries the host's
        // mark, so the panel stands its own redraw timer down and the
        // pump's retrace beat is the frame's one clock. Unmarked, both
        // clocks paint and a nested rack reads its 60 Hz display as 117.
        assert!(
            nice_common::frame::host_paced(child),
            "the seat stamps the child it hosts its editor in"
        );
        // And the paint is not parked: the park mark is a drag's doing, and
        // nothing holds this frame in a drag loop. The witness cannot drag a
        // window on anyone's desktop, so this is as far as the park travels
        // here — its far half is the pump standing down in `nice-clap-host`,
        // and its near half is the `frame_moving` answer the beat reads.
        assert!(
            !nice_common::frame::paint_parked(child),
            "a seat nobody is dragging paints freely"
        );
        assert!(!rack_window_input::frame_dragging(hwnd));
        // The client is the saved size: the frame was fitted to the editor,
        // not the other way around.
        assert_eq!(rack_window_input::frame_client(hwnd), Some((500, 360)));

        // Two beats of a frame at rest: the first sees the place, the second
        // commits the geometry. And the size is the plugin's, not the
        // caller's: the frame was opened at 500 wide, the settle asked the
        // tuner what shape it may be, and its `adjust_size` answered with
        // its own step — a couple of pixels away. The remembered geometry
        // says what the frame actually is, which is what the next open
        // hands back as the saved size.
        frames.service(&mut runtime, 1.0);
        frames.service(&mut runtime, 1.0);
        let geometry = runtime
            .editor_geometry
            .get(&NodeId(1))
            .copied()
            .expect("a frame at rest is remembered");
        assert_eq!(geometry.position, Some([-32000, -32000]));
        assert!(
            geometry.size[0].abs_diff(500) <= 4 && geometry.size[1] == 360,
            "the frame stands at the shape its plugin agreed to: {geometry:?}"
        );
        assert_eq!(
            rack_window_input::frame_client(hwnd),
            Some((geometry.size[0], geometry.size[1])),
            "the remembered size and the live client are the one number"
        );

        frames.close_all(&mut runtime);
        rack_window_input::pump_queue(200);
        assert!(!rack_window_input::frame_lives(hwnd));
        assert!(!frames.standing());
        assert!(
            !runtime
                .session
                .as_ref()
                .is_some_and(|session| session.has_editor(NodeId(1))),
            "the editor went down through the host, not with the frame"
        );
    }
}
