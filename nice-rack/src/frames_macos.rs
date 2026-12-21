//! Child editor windows for a Rack embedded in an AppKit host.
use crate::{EditorGeometry, editors::Paint, routing::NodeId, runtime::Runtime};
use nice_clap_host::EditorEvent;
use rack_window_input::CocoaFrame;
use std::{collections::BTreeMap, sync::Arc};
use winit::raw_window_handle::HasWindowHandle;

struct Seat {
    window: Arc<CocoaFrame>,
    title: String,
    agreed: [u32; 2],
    paint: Paint,
}

#[derive(Default)]
pub(crate) struct Frames {
    seats: BTreeMap<NodeId, Seat>,
}

impl Frames {
    pub(crate) fn open(
        &mut self,
        rack: &mut Runtime,
        id: NodeId,
        parent: &impl HasWindowHandle,
    ) -> bool {
        if let Some(seat) = self.seats.get(&id) {
            if !seat.window.has_closed() {
                seat.window.show();
                return true;
            }
            self.close(rack, id);
        }
        let Some(card) = rack.cards.iter().find(|card| card.id == id) else {
            return false;
        };
        let Some(session) = rack.session.as_mut() else {
            return false;
        };
        let saved = rack.editor_geometry.get(&id).map(|geometry| geometry.size);
        let Ok(frame) = CocoaFrame::open(parent, &card.name, saved.unwrap_or([640, 480])) else {
            return false;
        };
        // The CLAP editor and the seat both retain the parent view on this thread.
        #[allow(clippy::arc_with_non_send_sync)]
        let window = Arc::new(frame);
        let Ok((size, resizable)) =
            session.open_editor(id, Arc::clone(&window), saved, window.scale_factor())
        else {
            return false;
        };
        window.set_resizable(resizable);
        window.set_client_size(size);
        if let Some(shape) = session.editor_shape(id)
            && let Some(ratio) = shape.ratio
        {
            let minimum = shape.minimum.unwrap_or([1, 1]).map(f64::from);
            let _ = nice_common::set_drag_aspect(&*window, Some((ratio, minimum)));
        }
        window.show();
        self.seats.insert(
            id,
            Seat {
                window,
                title: card.name.clone(),
                agreed: size,
                paint: Paint::default(),
            },
        );
        true
    }

    pub(crate) fn sample_paint(&mut self, id: NodeId) -> Option<(Paint, u64)> {
        let seat = self.seats.get_mut(&id)?;
        let micros = nice_common::editor_work_total(&*seat.window)?;
        Some(seat.paint.observe_work(micros))
    }

    /// The returned refusals are the Linux contract, and this door answers
    /// with none: its frames either open or say so at once.
    pub(crate) fn service(
        &mut self,
        rack: &mut Runtime,
        _scale: f32,
    ) -> Vec<(crate::routing::NodeId, String)> {
        if self.seats.is_empty() || rack.session.is_none() {
            return Vec::new();
        }
        let events = rack
            .session
            .as_ref()
            .map(|session| session.editor_events())
            .unwrap_or_default();
        for (id, event) in events {
            if !self.seats.contains_key(&id) {
                continue;
            }
            match event {
                EditorEvent::Closed => self.close(rack, id),
                EditorEvent::Resize(width, height) => {
                    if let Some(seat) = self.seats.get(&id)
                        && !seat.window.live_resize()
                    {
                        seat.window.set_client_size([width, height]);
                    }
                }
                EditorEvent::Show | EditorEvent::Hide => {}
            }
        }
        let mut closed = Vec::new();
        let mut changed = false;
        for (&id, seat) in &mut self.seats {
            let Some(card) = rack.cards.iter().find(|card| card.id == id) else {
                closed.push(id);
                continue;
            };
            let Some(session) = rack
                .session
                .as_mut()
                .filter(|session| session.has_editor(id))
            else {
                closed.push(id);
                continue;
            };
            if seat.window.has_closed() {
                closed.push(id);
                continue;
            }
            if seat.title != card.name {
                seat.window.rename(&card.name);
                seat.title.clone_from(&card.name);
            }
            let size = seat.window.client_size();
            if size != seat.agreed {
                match session.resize_editor(id, size) {
                    Ok(agreed) => seat.agreed = agreed,
                    Err(error) => {
                        rack.message = error;
                        continue;
                    }
                }
            }
            // AppKit owns the frame during live resize. Follow it with the
            // editor and apply any plugin-specific rounding once the drag ends.
            if seat.window.live_resize() {
                continue;
            }
            seat.window.set_client_size(seat.agreed);
            let geometry = EditorGeometry {
                position: rack
                    .editor_geometry
                    .get(&id)
                    .and_then(|saved| saved.position),
                size: seat.agreed,
            };
            if rack.editor_geometry.get(&id) != Some(&geometry) {
                rack.editor_geometry.insert(id, geometry);
                changed = true;
            }
        }
        for id in closed {
            self.close(rack, id);
        }
        if changed {
            rack.persist_document();
        }
        Vec::new()
    }

    fn close(&mut self, rack: &mut Runtime, id: NodeId) {
        if let Some(seat) = self.seats.remove(&id) {
            if let Some(session) = rack.session.as_mut() {
                session.close_editor(id);
            }
            drop(seat);
        }
    }

    pub(crate) fn close_all(&mut self, rack: &mut Runtime) {
        for id in self.seats.keys().copied().collect::<Vec<_>>() {
            self.close(rack, id);
        }
    }
}
