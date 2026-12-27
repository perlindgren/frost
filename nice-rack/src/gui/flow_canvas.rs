//! Geometry and cables derived from the structural routing tree. No connection
//! is inferred from columns or a card happening to share a row with a junction.
use super::*;
use crate::layout::Flow;
#[derive(Clone, Copy)]
struct Port {
    at: [f32; 2],
    lanes: usize,
    meter: Option<(NodeId, bool)>,
}
struct Cable {
    from: Port,
    to: Port,
    via: f32,
}
pub(super) struct PaintInput {
    pub mouse: Option<[f32; 2]>,
    pub broke: bool,
    pub clicked: bool,
    pub gate: f32,
}
pub(super) struct Canvas {
    pub frame: Geometry,
    pub forks: Vec<ForkMark>,
    cables: Vec<Cable>,
    next_scope: usize,
    scope_ids: Vec<Vec<NodeId>>,
}
const SERIAL_GAP: f32 = COLUMN_STEP - CARD_WIDTH;
const FORK_LEAD: f32 = 64.0;
impl Canvas {
    // Pixel spans include both fork leads; logical Flow widths remain unchanged.
    fn span(root: &Flow) -> f32 {
        match root {
            Flow::Empty => 0.0,
            Flow::Plugin { .. } => CARD_WIDTH,
            Flow::Series(children) => {
                children.iter().map(Self::span).sum::<f32>()
                    + SERIAL_GAP * children.len().saturating_sub(1) as f32
            }
            Flow::Parallel(children) => {
                children.iter().map(Self::span).fold(0.0, f32::max) + 2.0 * FORK_LEAD
            }
        }
    }
    pub fn content_width(root: &Flow) -> f32 {
        2.0 * CARD_WIDTH
            + SERIAL_GAP
            + if matches!(root, Flow::Empty) {
                0.0
            } else {
                SERIAL_GAP + Self::span(root)
            }
    }
    pub fn new(
        root: &Flow,
        size: [f32; 2],
        offset: [f32; 2],
        shapes: &std::collections::BTreeMap<u64, (usize, usize)>,
        channels: [usize; 2],
    ) -> Self {
        let [w, h] = size;
        let [scroll, vertical] = offset;
        let [input, output] = channels;
        let top = h / 2.0 - 90.0;
        let bottom = -h / 2.0 + FOOT;
        let available = (top - bottom).max(112.0);
        let flow = (top + bottom) / 2.0;
        let rows = root.height().max(1);
        // Row spacing is a property of the rack, not of the window: a lane
        // row stands 140 px above the next even when the glass is too short
        // to hold them all. Then the rack runs off the bottom - clipped by
        // the drawable edge, complete under the trip the left button gives
        // it - instead of cramming its rows into a space the operator never
        // asked them to fit.
        let step = 140.0;
        let max_vertical = ((rows - 1) as f32 * step + 112.0 - available).max(0.0);
        let centre = if max_vertical > 0.0 {
            top - 56.0 - (rows - 1) as f32 * step / 2.0 + vertical.clamp(0.0, max_vertical)
        } else {
            flow
        };
        let input_x = -w / 2.0 + 273.0 - scroll;
        let mut canvas = Self {
            frame: Geometry {
                slots: Vec::new(),
                input: Slot {
                    id: INPUT_JACK,
                    x: input_x,
                    y: centre,
                },
                output: Slot {
                    id: NodeId(MASTER_WIRE_KEY),
                    x: input_x + Self::content_width(root) - CARD_WIDTH,
                    y: centre,
                },
                top,
                bottom,
                flow: centre,
                max_vertical,
                band: Band {
                    floor: apron_line(bottom, w),
                    ceil: top,
                },
            },
            forks: Vec::new(),
            cables: Vec::new(),
            next_scope: 0,
            scope_ids: Vec::new(),
        };
        let incoming = Port {
            at: [input_x + CARD_WIDTH / 2.0, centre],
            lanes: input,
            meter: Some((INPUT_JACK, true)),
        };
        let outgoing = Port {
            at: [canvas.frame.output.x - CARD_WIDTH / 2.0, centre],
            lanes: output,
            meter: Some((NodeId(MASTER_WIRE_KEY), false)),
        };
        if matches!(root, Flow::Empty) {
            canvas.connect(incoming, outgoing);
        } else {
            let (a, b) = canvas.build(
                root,
                input_x + CARD_WIDTH / 2.0 + SERIAL_GAP,
                centre,
                step,
                shapes,
                input,
            );
            canvas.connect(incoming, a);
            canvas.connect(b, outgoing);
        }
        canvas
    }
    fn connect(&mut self, from: Port, to: Port) {
        let from_join = self
            .forks
            .iter()
            .any(|mark| mark.side == Side::Join && [mark.x, mark.y] == from.at);
        self.cables.push(Cable {
            from,
            to,
            via: if from.meter.is_none() && !from_join {
                from.at[0]
            } else if to.meter.is_none() {
                to.at[0]
            } else {
                (from.at[0] + to.at[0]) / 2.0
            },
        });
    }
    fn build(
        &mut self,
        root: &Flow,
        x: f32,
        y: f32,
        step: f32,
        shapes: &std::collections::BTreeMap<u64, (usize, usize)>,
        input: usize,
    ) -> (Port, Port) {
        match root {
            Flow::Plugin { id, .. } => {
                let (inputs, outputs) = shapes[id];
                self.frame.slots.push(Slot {
                    id: NodeId(*id),
                    x: x + CARD_WIDTH / 2.0,
                    y,
                });
                (
                    Port {
                        at: [x, y],
                        lanes: inputs,
                        meter: Some((NodeId(*id), false)),
                    },
                    Port {
                        at: [x + CARD_WIDTH, y],
                        lanes: outputs,
                        meter: Some((NodeId(*id), true)),
                    },
                )
            }
            Flow::Series(children) => {
                let mut column = x;
                let mut first = None;
                let mut previous = None;
                for child in children {
                    let (a, b) = self.build(
                        child,
                        column,
                        y,
                        step,
                        shapes,
                        previous.map_or(input, |p: Port| p.lanes),
                    );
                    if let Some(prev) = previous {
                        self.connect(prev, a);
                    } else {
                        first = Some(a);
                    }
                    previous = Some(b);
                    column += Self::span(child) + SERIAL_GAP;
                }
                (first.unwrap(), previous.unwrap())
            }
            Flow::Parallel(children) => {
                let scope = self.next_scope;
                self.next_scope += 1;
                self.scope_ids
                    .push(root.ids().into_iter().map(NodeId).collect());
                let split = Port {
                    at: [x, y],
                    lanes: input,
                    meter: None,
                };
                let mut exits = Vec::new();
                let mut row = y + (root.height() - 1) as f32 * step / 2.0;
                let anchor = NodeId(root.ids()[0]);
                self.forks.push(ForkMark {
                    wire_target: None,
                    scope: Some(scope),
                    anchor,
                    x: split.at[0],
                    y,
                    side: Side::Split,
                });
                for child in children {
                    let height = child.height();
                    let cy = row - (height - 1) as f32 * step / 2.0;
                    let child_x = x
                        + FORK_LEAD
                        + (Self::span(root) - 2.0 * FORK_LEAD - Self::span(child)) / 2.0;
                    let (a, b) = self.build(child, child_x, cy, step, shapes, input);
                    self.connect(split, a);
                    exits.push(b);
                    row -= height as f32 * step;
                }
                let join = Port {
                    at: [x + Self::span(root), y],
                    lanes: exits.iter().map(|p| p.lanes).max().unwrap_or(input),
                    meter: None,
                };
                for exit in exits {
                    self.connect(exit, join);
                }
                self.forks.push(ForkMark {
                    wire_target: None,
                    scope: Some(scope),
                    anchor,
                    x: join.at[0],
                    y,
                    side: Side::Join,
                });
                (split, join)
            }
            Flow::Empty => unreachable!("normalized expression"),
        }
    }
    fn segments(&self, cable: &Cable) -> Vec<([f32; 2], [f32; 2])> {
        if (cable.from.at[1] - cable.to.at[1]).abs() < 0.5 {
            return vec![(cable.from.at, cable.to.at)];
        }
        vec![
            (cable.from.at, [cable.via, cable.from.at[1]]),
            ([cable.via, cable.from.at[1]], [cable.via, cable.to.at[1]]),
            ([cable.via, cable.to.at[1]], cable.to.at),
        ]
    }
    fn owner(cable: &Cable) -> Option<(NodeId, bool)> {
        if cable.from.meter == Some((INPUT_JACK, true)) {
            cable.from.meter
        } else {
            cable.to.meter.or(cable.from.meter)
        }
    }
    /// Every straight cable between two metered jacks is one insertion gap,
    /// the rack's own `IN` and `OUT` cards included: the wire a chain ends
    /// on is a gap like any other, so it gets the same bar and the same
    /// shoulder. Only the empty rack's lone `IN`-to-`OUT` cable is skipped,
    /// because a placement hangs off a card and that stretch has none.
    pub fn run_targets(&self, moving: Option<NodeId>) -> Vec<WireRun> {
        self.cables
            .iter()
            .filter_map(|cable| {
                let (Some((from, true)), Some((to, false))) = (cable.from.meter, cable.to.meter)
                else {
                    return None;
                };
                let rack_only = from == INPUT_JACK && to.0 == MASTER_WIRE_KEY;
                if rack_only || moving == Some(from) || moving == Some(to) {
                    return None;
                }
                Some(WireRun {
                    card: from,
                    to,
                    x0: cable.from.at[0],
                    x1: cable.to.at[0],
                    y: cable.from.at[1],
                    // The cable's own lanes at its head: where a conversion
                    // circle rides the cable its two ends differ, and the
                    // circle's mark — not this number — tells the halves
                    // apart. Where no circle rides it, this is the wire.
                    width: Channels::new(cable.from.lanes as u8),
                })
            })
            .collect()
    }
    pub fn fork_targets(&self, moving: Option<NodeId>) -> Vec<ForkMark> {
        self.forks
            .iter()
            .copied()
            .filter_map(|mut mark| {
                let cable = self.cables.iter().find(|c| {
                    if mark.side == Side::Split {
                        c.to.at == [mark.x, mark.y]
                    } else {
                        c.from.at == [mark.x, mark.y]
                    }
                })?;
                let mut segments = self.segments(cable);
                if mark.side == Side::Split {
                    segments.reverse();
                }
                mark.wire_target = segments.into_iter().find_map(|(mut a, mut b)| {
                    if a == b {
                        return None;
                    }
                    if (a[1] - b[1]).abs() < 0.5 {
                        if a == [mark.x, mark.y] {
                            a[0] += RING_CLEAR;
                        }
                        if b == [mark.x, mark.y] {
                            b[0] -= RING_CLEAR;
                        }
                        if let Some((id, true)) = cable.from.meter {
                            let source = self
                                .frame
                                .slots
                                .iter()
                                .chain(std::iter::once(&self.frame.input))
                                .find(|s| s.id == id)?;
                            a[0] = a[0].max(wire_box_x(source.x, true) + STUB_HALF);
                        }
                        if let Some((id, false)) = cable.to.meter {
                            let target = self
                                .frame
                                .slots
                                .iter()
                                .chain(std::iter::once(&self.frame.output))
                                .find(|s| s.id == id)?;
                            b[0] = b[0].min(wire_box_x(target.x, false) - STUB_HALF);
                        }
                        (b[0] > a[0]).then_some([(a[0] + b[0]) / 2.0, a[1]])
                    } else {
                        let direction = (b[1] - a[1]).signum();
                        if a == [mark.x, mark.y] {
                            a[1] += direction * RING_CLEAR;
                        }
                        if b == [mark.x, mark.y] {
                            b[1] -= direction * RING_CLEAR;
                        }
                        Some([a[0], (a[1] + b[1]) / 2.0])
                    }
                });
                mark.wire_target?;
                if Some(mark.anchor) == moving {
                    // A ring remains usable while its first plugin is being dragged.
                    // Its group's IDs were captured when geometry was built.
                    mark.anchor = *self
                        .scope_ids
                        .get(mark.scope?)?
                        .iter()
                        .find(|id| Some(**id) != moving)?;
                }
                Some(mark)
            })
            .collect()
    }
    pub fn gaps(&self, open: impl Fn(u64, bool) -> bool) -> Vec<WireGap> {
        let mut gaps = Vec::new();
        for slot in self
            .frame
            .slots
            .iter()
            .chain(std::iter::once(&self.frame.input))
            .chain(std::iter::once(&self.frame.output))
        {
            for side in [false, true] {
                if (slot.id == INPUT_JACK && !side)
                    || (slot.id.0 == MASTER_WIRE_KEY && side)
                    || !open(slot.id.0, side)
                {
                    continue;
                }
                let source = if !side {
                    self.cables
                        .iter()
                        .find(|c| c.to.meter == Some((slot.id, false)))
                        .and_then(|c| c.from.meter)
                } else {
                    None
                };
                let anchor = source.and_then(|(id, _)| {
                    self.frame
                        .slots
                        .iter()
                        .chain(std::iter::once(&self.frame.input))
                        .find(|s| s.id == id)
                });
                gaps.push(if let Some(source) = anchor {
                    meter_gap(wire_box_x(source.x, true), slot.y, true)
                } else {
                    meter_gap(wire_box_x(slot.x, side), slot.y, side)
                });
            }
        }
        gaps
    }
    pub fn marks(&self, found: &[Junction]) -> Vec<WidthMark> {
        found
            .iter()
            .filter_map(|mark| {
                let cable = mark
                    .to
                    .and_then(|id| self.cables.iter().find(|c| c.to.meter == Some((id, false))))
                    .or_else(|| {
                        mark.from.and_then(|id| {
                            self.cables
                                .iter()
                                .find(|c| c.from.meter == Some((id, true)))
                        })
                    })
                    .or_else(|| {
                        self.cables
                            .iter()
                            .find(|c| c.to.meter == Some((NodeId(MASTER_WIRE_KEY), false)))
                    })?;
                let mut candidates = self.segments(cable);
                // Prefer the run nearest the receiving plugin (or output jack).
                if mark.to.is_some() {
                    candidates.reverse();
                }
                candidates.into_iter().find_map(|(mut a, mut b)| {
                    let vertical = (a[0] - b[0]).abs() < 0.5;
                    if !vertical {
                        if let Some((id, true)) = cable.from.meter {
                            let x = if id == INPUT_JACK {
                                self.frame.input.x
                            } else {
                                self.frame.slots.iter().find(|s| s.id == id)?.x
                            };
                            a[0] = a[0].max(wire_box_x(x, true) + STUB_HALF);
                        } else {
                            a[0] += MIXER_RING;
                        }
                        if let Some((id, false)) = cable.to.meter {
                            let x = if id.0 == MASTER_WIRE_KEY {
                                self.frame.output.x
                            } else {
                                self.frame.slots.iter().find(|s| s.id == id)?.x
                            };
                            b[0] = b[0].min(wire_box_x(x, false) - STUB_HALF);
                        } else {
                            b[0] -= MIXER_RING;
                        }
                    }
                    let (start, end) = if vertical { (a[1], b[1]) } else { (a[0], b[0]) };
                    let lo = start.min(end) + MARK_HIT;
                    let hi = start.max(end) - MARK_HIT;
                    (hi >= lo).then_some(WidthMark {
                        id: mark.id,
                        inputs: mark.inputs.count(),
                        outputs: mark.outputs.count(),
                        cross: if vertical { a[0] } else { a[1] },
                        lo,
                        hi,
                        vertical,
                        forward: if end >= start { 1.0 } else { -1.0 },
                    })
                })
            })
            .collect()
    }
    /// The wire a right-press on empty cable claims: the owner of the
    /// first cable with a horizontal stretch under the point. Vertical
    /// risers belong to no wire, and a cable's own metered end owns the
    /// break made on its run.
    pub(super) fn break_owner(&self, mouse: Option<[f32; 2]>) -> Option<(NodeId, bool)> {
        self.cables.iter().find_map(|cable| {
            self.segments(cable)
                .iter()
                .any(|(a, b)| {
                    (a[1] - b[1]).abs() < 0.5
                        && b[0] > a[0]
                        && hit(
                            mouse,
                            (a[0] + b[0]) / 2.0,
                            a[1],
                            (b[0] - a[0]) / 2.0,
                            BREAK_HALF,
                        )
                })
                .then(|| Self::owner(cable))
                .flatten()
        })
    }
    pub fn paint(
        &self,
        ui: &mut RackUi,
        rack: &mut Runtime,
        ctx: &mut Context,
        input: PaintInput,
        marks: &[WidthMark],
    ) {
        let PaintInput {
            mouse,
            broke,
            clicked,
            gate,
        } = input;
        let color = style::WIRE;
        // The right button reads the cable. A conversion circle standing
        // on a lane's short lead parks at its middle — exactly where the
        // finger points — and it is a left-hand handle only: beneath the
        // ring the cable is the same cable, and it answers the cut like
        // any other stretch of itself.
        if broke && let Some((id, side)) = self.break_owner(mouse) {
            ui.toggle_wire(rack, id.0, side);
        }
        let mut gaps = self.gaps(|id, side| ui.wire_open(&*rack, id, side));
        for slot in &self.frame.slots {
            if rack.bypassed(slot.id.0) {
                gaps.push(WireGap {
                    start: wire_box_x(slot.x, false),
                    end: slot.x - CARD_WIDTH / 2.0,
                    y: slot.y,
                });
                gaps.push(WireGap {
                    start: slot.x + CARD_WIDTH / 2.0,
                    end: wire_box_x(slot.x, true),
                    y: slot.y,
                });
                for segment in bypass_path(slot.x, slot.y, 10.0).windows(2) {
                    banded_line(
                        ctx,
                        self.frame.band,
                        segment[0],
                        segment[1],
                        nice_common::knob::AMBER,
                        2.0,
                        0.18,
                    );
                }
            }
        }
        for cable in &self.cables {
            for (a, b) in self.segments(cable) {
                if (a[1] - b[1]).abs() < 0.5 {
                    for (from, to, lanes) in
                        width_runs(a[0], b[0], cable.from.lanes, a[1], marks, &ui.mark_offsets)
                    {
                        wire_segment(ctx, from, to, a[1], color, lanes, &gaps, self.frame.band);
                    }
                } else {
                    wire_riser(
                        ctx,
                        a[0],
                        a[1],
                        b[1],
                        color,
                        cable.from.lanes,
                        self.frame.band,
                    );
                }
            }
        }
        for slot in &self.frame.slots {
            if rack.bypassed(slot.id.0) {
                continue;
            }
            for side in [false, true] {
                let x = wire_box_x(slot.x, side);
                let key = (slot.id.0, side);
                // The stub answers the band like every other shape: cut to
                // the glass where it crosses, and silent to the click when
                // no part of it survives to be seen.
                let Some((sy, shalf)) = self.frame.band.rect(slot.y, STUB_TALL) else {
                    continue;
                };
                if clicked && ui.choosing.is_none() && hit(mouse, x, sy, STUB_HALF, shalf) {
                    let meter = ui
                        .wire_meters
                        .entry(key)
                        .or_insert_with(|| new_wire_meter(0.0, rack.hot(slot.id.0, side), now()));
                    meter.open = !meter.open;
                    ui.acknowledge_clip(rack, MeterPos::Wire(slot.id.0, side));
                }
                ctx.rectangle(
                    x,
                    sy,
                    STUB_HALF,
                    shalf,
                    stub_color(ui.wire_meters.get(&key), gate, color),
                    0.25,
                );
                if rack.hot(slot.id.0, side) && stub_is_folded(&ui.wire_meters, key) {
                    hot_outline(ctx, x, sy, STUB_HALF, shalf);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn n(id: u64) -> Flow {
        Flow::plugin(id)
    }
    fn s(c: Vec<Flow>) -> Flow {
        Flow::series(c)
    }
    fn p(c: Vec<Flow>) -> Flow {
        Flow::parallel(c)
    }
    fn view(root: &Flow) -> Canvas {
        let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
        Canvas::new(root, [1800.0, 1000.0], [0.0, 0.0], &shapes, [1, 2])
    }
    #[test]
    fn an_open_lanes_wire_shows_its_gap_in_the_lead() {
        // The drawing side of a break: when a lane wire's switch stands
        // open, the cable drawn for it must be drawn in two pieces with
        // the gap between - the amber stub alone is half a sentence,
        // and an operator who sees a whole wire has every right to
        // doubt the cut is real.
        let canvas = view(&p(vec![n(1), n(2)]));
        let gaps = canvas.gaps(|id, side| id == 2 && !side);
        let slot = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == NodeId(2))
            .unwrap();
        assert!(
            gaps.iter()
                .any(|gap| (gap.y - slot.y).abs() < 0.5 && gap.end < slot.x),
            "the open input wears its gap on its own row, short of the card"
        );
        let cable = canvas
            .cables
            .iter()
            .find(|c| Canvas::owner(c) == Some((NodeId(2), false)))
            .unwrap();
        let (a, b) = canvas
            .segments(cable)
            .into_iter()
            .find(|(a, b)| (a[1] - b[1]).abs() < 0.5 && b[0] - a[0] > 8.0)
            .unwrap();
        let runs = connected_runs(a[0], b[0], a[1], &gaps);
        assert_eq!(
            runs.len(),
            2,
            "the drawn lead is two pieces with the gap between"
        );
        assert!(
            runs[1].0 - runs[0].1 >= BREAK_GAP - 0.01,
            "the hole in the lead is the full break's width"
        );
    }
    #[test]
    fn the_row_spacing_is_the_racks_and_not_the_windows() {
        // The ruling on squeeze: three lanes keep their 140 px of air in
        // every window. A glass too short for the rack clips the bottom
        // lane and leaves the trip to reach it; it never compresses the
        // rows into a stack the operator did not ask for.
        let root = p(vec![n(1), n(2), n(3)]);
        let shapes = root
            .ids()
            .into_iter()
            .map(|id| (id, (1, 1)))
            .collect::<std::collections::BTreeMap<_, _>>();
        let tall = Canvas::new(&root, [1800.0, 1000.0], [0.0, 0.0], &shapes, [1, 1]);
        let short = Canvas::new(&root, [1800.0, 320.0], [0.0, 0.0], &shapes, [1, 1]);
        for frame in [&tall.frame, &short.frame] {
            let mut ys = frame.slots.iter().map(|slot| slot.y).collect::<Vec<_>>();
            ys.sort_by(|a, b| b.total_cmp(a));
            assert_eq!(ys.len(), 3, "every lane stands on its own row");
            assert!(
                (ys[0] - ys[1] - 140.0).abs() < 0.01 && (ys[1] - ys[2] - 140.0).abs() < 0.01,
                "the rows keep the rack's own 140 px of air, in a short window too"
            );
        }
        assert_eq!(
            tall.frame.max_vertical, 0.0,
            "the tall glass holds the whole rack"
        );
        assert!(
            short.frame.max_vertical > 0.0,
            "the short glass scrolls instead of squeezing"
        );
    }

    #[test]
    fn a_right_press_on_either_lanes_wire_breaks_that_lanes_wire() {
        // `in → [top ∥ bottom] → out`. Every lane's drawn cable, both
        // sides, must answer the right button at its middle and at both
        // of the ends a finger aims at: the report was that the lower
        // lane's cables could not be cut at all, on either side.
        let canvas = view(&p(vec![n(1), n(2)]));
        let bottom = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == NodeId(2))
            .unwrap();
        assert!(
            bottom.y < canvas.frame.flow,
            "card 2 stands on the lower row"
        );
        for id in [1u64, 2] {
            for side in [false, true] {
                let cable = canvas
                    .cables
                    .iter()
                    .find(|c| Canvas::owner(c) == Some((NodeId(id), side)))
                    .unwrap();
                let (a, b) = canvas
                    .segments(cable)
                    .into_iter()
                    .find(|(a, b)| (a[1] - b[1]).abs() < 0.5 && b[0] - a[0] > 8.0)
                    .unwrap();
                for (where_, point) in [
                    ("middle", [(a[0] + b[0]) / 2.0, a[1]]),
                    ("near end", [a[0] + 6.0, a[1]]),
                    ("far end", [b[0] - 6.0, a[1]]),
                ] {
                    assert_eq!(
                        canvas.break_owner(Some(point)),
                        Some((NodeId(id), side)),
                        "card {id} {where_} wire at [{}, {}]",
                        point[0],
                        point[1]
                    );
                }
            }
        }
    }
    #[test]
    fn a_nested_fork_has_distinct_ports_and_no_overlapping_cards() {
        let root = p(vec![
            s(vec![n(1), p(vec![n(2), n(3)]), n(4)]),
            s(vec![n(5), n(6), n(7)]),
        ]);
        let canvas = view(&root);
        assert_eq!(canvas.frame.slots.len(), 7);
        for (i, a) in canvas.frame.slots.iter().enumerate() {
            for b in &canvas.frame.slots[i + 1..] {
                assert!((a.x - b.x).abs() >= COLUMN_STEP || (a.y - b.y).abs() >= 116.0);
            }
        }
        assert_eq!(canvas.forks.len(), 4);
        let slot = |id| {
            canvas
                .frame
                .slots
                .iter()
                .find(|s| s.id == NodeId(id))
                .unwrap()
        };
        assert!(slot(2).y > slot(3).y && slot(3).y > slot(5).y);
        assert!(slot(1).x < slot(2).x && slot(2).x < slot(4).x);
        assert!(
            canvas
                .cables
                .iter()
                .any(|c| c.from.meter == Some((NodeId(5), true))
                    && c.to.meter == Some((NodeId(6), false)))
        );
        assert!(
            !canvas
                .cables
                .iter()
                .any(|c| c.from.meter == Some((NodeId(1), true))
                    && c.to.meter == Some((NodeId(6), false)))
        );
    }
    #[test]
    fn card_drag_zones_dispatch_to_the_structural_operation() {
        for (point, placement) in [
            ([-89.0, 0.0], crate::layout::Placement::Before),
            ([89.0, 0.0], crate::layout::Placement::After),
            ([0.0, 40.0], crate::layout::Placement::Above),
            ([0.0, -40.0], crate::layout::Placement::Below),
        ] {
            let root = p(vec![s(vec![n(1), n(2)]), n(3)]);
            let canvas = view(&root);
            let target = canvas
                .frame
                .slots
                .iter()
                .find(|s| s.id == NodeId(2))
                .unwrap();
            let at = Some([target.x + point[0], target.y + point[1]]);
            for moving in [None, Some(NodeId(3))] {
                let selected = target_at(
                    at,
                    &canvas.frame.slots,
                    moving,
                    &DropZones::default(),
                    canvas.frame.top,
                    canvas.frame.bottom,
                    1800.0,
                )
                .unwrap();
                assert_eq!(selected.card, NodeId(2));
                assert_eq!(crate::layout::Placement::from(selected.side), placement);
                let edited = root
                    .edit_scoped(
                        crate::layout::Edit::Move {
                            id: 3,
                            target: selected.card.0,
                            placement: selected.side.into(),
                        },
                        selected.scope,
                    )
                    .unwrap();
                assert_eq!(
                    edited,
                    root.edit(crate::layout::Edit::Move {
                        id: 3,
                        target: 2,
                        placement
                    })
                    .unwrap()
                );
            }
        }
    }
    #[test]
    fn ring_drag_targets_the_exact_group_not_the_innermost_group_of_its_anchor() {
        let root = p(vec![s(vec![p(vec![n(1), n(2)]), n(3)]), n(4)]);
        let canvas = view(&root);
        let forks = canvas.fork_targets(Some(NodeId(4)));
        for mark in &forks {
            assert!(
                target_at(
                    Some([mark.x, mark.y]),
                    &canvas.frame.slots,
                    Some(NodeId(4)),
                    &DropZones {
                        joins: &forks,
                        runs: &[]
                    },
                    canvas.frame.top,
                    canvas.frame.bottom,
                    1800.0
                )
                .is_none(),
                "the circle is not an insertion target"
            );
            let point = fork_drop_point(mark);
            assert!(
                (point[0] - mark.x).abs() > MIXER_RING || (point[1] - mark.y).abs() > MIXER_RING
            );
            let target = target_at(
                Some(fork_drop_point(mark)),
                &canvas.frame.slots,
                Some(NodeId(4)),
                &DropZones {
                    joins: &forks,
                    runs: &[],
                },
                canvas.frame.top,
                canvas.frame.bottom,
                1800.0,
            )
            .unwrap();
            assert_eq!(target.scope, mark.scope);
            let edited = root
                .edit_scoped(
                    crate::layout::Edit::Move {
                        id: 4,
                        target: target.card.0,
                        placement: target.side.into(),
                    },
                    target.scope,
                )
                .unwrap();
            if mark.scope == Some(0) {
                assert_eq!(
                    edited,
                    if mark.side == Side::Split {
                        s(vec![n(4), p(vec![n(1), n(2)]), n(3)])
                    } else {
                        s(vec![p(vec![n(1), n(2)]), n(3), n(4)])
                    }
                );
            } else {
                assert_eq!(
                    edited,
                    if mark.side == Side::Split {
                        s(vec![n(4), p(vec![n(1), n(2)]), n(3)])
                    } else {
                        s(vec![p(vec![n(1), n(2)]), n(4), n(3)])
                    }
                );
            }
        }
    }
    #[test]
    fn self_drops_empty_space_and_escape_do_not_retarget_a_neighbour() {
        let canvas = view(&s(vec![n(1), n(2)]));
        let slot = canvas.frame.slots[0];
        assert!(
            target_at(
                Some([slot.x, slot.y]),
                &canvas.frame.slots,
                Some(slot.id),
                &DropZones::default(),
                canvas.frame.top,
                canvas.frame.bottom,
                1800.0
            )
            .is_none()
        );
        assert!(
            target_at(
                Some([10000.0, slot.y]),
                &canvas.frame.slots,
                None,
                &DropZones::default(),
                canvas.frame.top,
                canvas.frame.bottom,
                1800.0
            )
            .is_none()
        );
        assert!(
            target_at(
                None,
                &canvas.frame.slots,
                Some(slot.id),
                &DropZones::default(),
                canvas.frame.top,
                canvas.frame.bottom,
                1800.0
            )
            .is_none()
        );
    }
    #[test]
    fn the_cable_into_the_out_card_is_a_gap_like_the_rest() {
        // The chain ends on the rack's own `OUT` card. Nothing places or
        // drags that card, but the wire reaching it is a stretch of open
        // canvas between two cards like any other, so it offers its own
        // gap: the bar stands at the cable's midpoint, and a card dropped
        // there lands to the right of the last card of the chain.
        let root = s(vec![n(1), n(2)]);
        let canvas = view(&root);
        let runs = canvas.run_targets(None);
        let tail = runs
            .iter()
            .find(|run| run.to.0 == MASTER_WIRE_KEY)
            .expect("the last card reaches `OUT` across a gap");
        let centre = [(tail.x0 + tail.x1) / 2.0, tail.y];
        let hit = target_at(
            Some(centre),
            &canvas.frame.slots,
            None,
            &DropZones {
                joins: &[],
                runs: &runs,
            },
            canvas.frame.top,
            canvas.frame.bottom,
            1800.0,
        );
        assert_eq!(
            hit,
            Some(Target {
                scope: None,
                card: NodeId(2),
                side: Side::Right
            })
        );
        // The same holds at the head: `IN` feeds the first card across a
        // gap, and both ends are measured from card edges, so the bar
        // never stands on top of a card.
        let head = runs
            .iter()
            .find(|run| run.card == INPUT_JACK)
            .expect("`IN` reaches the head card across a gap");
        assert!(head.x0 < head.x1 && tail.x0 < tail.x1);
        for run in [head, tail] {
            let point = [(run.x0 + run.x1) / 2.0, run.y];
            let jacks = [canvas.frame.input, canvas.frame.output];
            for slot in canvas.frame.slots.iter().chain(jacks.iter()) {
                assert!((point[0] - slot.x).abs() > CARD_WIDTH / 2.0);
            }
        }
    }
    #[test]
    fn an_empty_rack_offers_no_gap_because_it_has_no_cards() {
        // With nothing between them, `IN` and `OUT` face each other across
        // one bare cable. A placement hangs off a card, and this stretch
        // names no card to hang one on, so it stays silent.
        let root = Flow::Empty;
        let canvas = view(&root);
        assert!(canvas.run_targets(None).is_empty());
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    fn n(id: u64) -> Flow {
        Flow::plugin(id)
    }
    fn s(c: Vec<Flow>) -> Flow {
        Flow::series(c)
    }
    fn p(c: Vec<Flow>) -> Flow {
        Flow::parallel(c)
    }
    #[test]
    fn replay_the_whole_session_through_actual_drag_hit_testing() {
        let mut root = s(vec![n(1), p(vec![s(vec![n(2), n(4)]), n(3)])]);
        let steps = [
            (3, 2, Side::Right),
            (2, 4, Side::Below),
            (1, 2, Side::Left),
            (2, 4, Side::Right),
            (5, 1, Side::Left),
            (5, 2, Side::Below),
            (3, 4, Side::Above),
            (2, 3, Side::Right),
            (5, 2, Side::Right),
        ];
        for (id, target, side) in steps {
            if !root.contains(id) {
                root = root.edit(crate::layout::Edit::Append { id }).unwrap();
            }
            let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
            let canvas = Canvas::new(&root, [2400.0, 1200.0], [0.0, 0.0], &shapes, [1, 2]);
            let target_slot = canvas
                .frame
                .slots
                .iter()
                .find(|s| s.id == NodeId(target))
                .unwrap();
            let (dx, dy) = match side {
                Side::Left => (-89.0, 0.0),
                Side::Right => (89.0, 0.0),
                Side::Above => (0.0, 40.0),
                Side::Below => (0.0, -40.0),
                _ => unreachable!(),
            };
            let forks = canvas.fork_targets(Some(NodeId(id)));
            let runs = canvas.run_targets(Some(NodeId(id)));
            let target = target_at(
                Some([target_slot.x + dx, target_slot.y + dy]),
                &canvas.frame.slots,
                Some(NodeId(id)),
                &DropZones {
                    joins: &forks,
                    runs: &runs,
                },
                canvas.frame.top,
                canvas.frame.bottom,
                2400.0,
            )
            .unwrap();
            assert_eq!(target.side, side);
            let target = crate::layout::DropTargets::new(&root, Some(id))
                .canonical(target)
                .unwrap();
            root = root
                .edit_scoped(
                    crate::layout::Edit::Move {
                        id,
                        target: target.card.0,
                        placement: target.side.into(),
                    },
                    target.scope,
                )
                .unwrap();
        }
        assert_eq!(root, p(vec![s(vec![n(3), n(2), n(5)]), n(4), n(1)]));
        let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
        let canvas = Canvas::new(&root, [2400.0, 1200.0], [0.0, 0.0], &shapes, [1, 2]);
        assert_eq!(
            canvas.forks.len(),
            2,
            "one three-way split and one three-way join"
        );
    }
}

#[cfg(test)]
mod serial_drop_tests {
    use super::*;
    #[test]
    fn both_halves_of_a_serial_wire_share_one_target_and_midpoint_bar() {
        let root = Flow::parallel(vec![
            Flow::series(vec![Flow::plugin(1), Flow::plugin(2)]),
            Flow::plugin(3),
        ]);
        let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
        let canvas = Canvas::new(&root, [1800.0, 1000.0], [0.0, 0.0], &shapes, [1, 2]);
        for moving in [None, Some(NodeId(3))] {
            let runs = canvas.run_targets(moving);
            assert_eq!(runs.len(), 1);
            let run = runs[0];
            let midpoint = [(run.x0 + run.x1) / 2.0, run.y];
            for fraction in [0.01, 0.25, 0.49, 0.51, 0.75, 0.99] {
                let target = target_at(
                    Some([run.x0 + (run.x1 - run.x0) * fraction, run.y]),
                    &canvas.frame.slots,
                    moving,
                    &DropZones {
                        joins: &[],
                        runs: &runs,
                    },
                    canvas.frame.top,
                    canvas.frame.bottom,
                    1800.0,
                )
                .unwrap();
                assert_eq!(target.card, NodeId(1));
                assert_eq!(target.side, Side::Right);
                let source = canvas
                    .frame
                    .slots
                    .iter()
                    .find(|s| s.id == target.card)
                    .unwrap();
                assert_eq!(serial_drop_point(&target, source, &runs), midpoint);
            }
            let destination = canvas
                .frame
                .slots
                .iter()
                .find(|s| s.id == NodeId(2))
                .unwrap();
            let before = Target {
                scope: None,
                card: NodeId(2),
                side: Side::Left,
            };
            assert_eq!(serial_drop_point(&before, destination, &runs), midpoint);
        }
    }
}

#[cfg(test)]
mod canonical_preview_tests {
    use super::*;
    #[test]
    fn adjacent_parallel_aliases_show_one_bar_halfway_between_the_branches() {
        let root = Flow::parallel(vec![Flow::plugin(1), Flow::plugin(2), Flow::plugin(3)]);
        let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
        let canvas = Canvas::new(&root, [1800.0, 1000.0], [0.0, 0.0], &shapes, [1, 2]);
        let targets = crate::layout::DropTargets::new(&root, None);
        let below = targets
            .canonical(Target {
                scope: None,
                card: NodeId(1),
                side: Side::Below,
            })
            .unwrap();
        let above = targets
            .canonical(Target {
                scope: None,
                card: NodeId(2),
                side: Side::Above,
            })
            .unwrap();
        assert_eq!(above, below);
        let slot = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == below.card)
            .unwrap();
        let point = parallel_drop_point(&below, slot, &canvas.frame.slots, Some(&targets));
        let a = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == NodeId(1))
            .unwrap();
        let b = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == NodeId(2))
            .unwrap();
        assert_eq!(point, [a.x, (a.y + b.y) / 2.0]);
    }
}

#[cfg(test)]
mod input_slot_tests {
    use super::*;
    #[test]
    fn the_input_to_first_plugin_slot_uses_the_cable_midpoint() {
        let root = Flow::series(vec![Flow::plugin(1), Flow::plugin(2), Flow::plugin(3)]);
        let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
        let canvas = Canvas::new(&root, [1800.0, 1000.0], [0.0, 0.0], &shapes, [1, 2]);
        let first = canvas
            .frame
            .slots
            .iter()
            .find(|s| s.id == NodeId(1))
            .unwrap();
        let expected = [(canvas.frame.input.x + first.x) / 2.0, first.y];
        for moving in [None, Some(NodeId(3))] {
            let runs = canvas.run_targets(moving);
            let run = runs.iter().find(|run| run.card == INPUT_JACK).unwrap();
            for f in [0.1, 0.5, 0.9] {
                let target = target_at(
                    Some([run.x0 + (run.x1 - run.x0) * f, run.y]),
                    &canvas.frame.slots,
                    moving,
                    &DropZones {
                        joins: &[],
                        runs: &runs,
                    },
                    canvas.frame.top,
                    canvas.frame.bottom,
                    1800.0,
                )
                .unwrap();
                assert_eq!(target.card, NodeId(1));
                assert_eq!(target.side, Side::Left);
                assert_eq!(serial_drop_point(&target, first, &runs), expected);
            }
        }
    }
}

#[cfg(test)]
mod nested_lead_tests {
    use super::*;
    #[test]
    fn nested_forks_have_accessible_leads_in_both_directions() {
        let n = Flow::plugin;
        for mirrored in [false, true] {
            let local = Flow::parallel(vec![n(2), n(5)]);
            let middle = if mirrored {
                Flow::series(vec![n(1), local])
            } else {
                Flow::series(vec![local, n(1)])
            };
            let root = Flow::parallel(vec![n(4), middle, n(3)]);
            let shapes = root.ids().into_iter().map(|id| (id, (1, 1))).collect();
            let canvas = Canvas::new(&root, [2800.0, 1400.0], [0.0, 0.0], &shapes, [1, 2]);
            let forks = canvas.fork_targets(Some(NodeId(1)));
            let runs = canvas.run_targets(Some(NodeId(1)));
            let outer_split = canvas
                .forks
                .iter()
                .find(|m| m.scope == Some(0) && m.side == Side::Split)
                .unwrap();
            let outer_join = canvas
                .forks
                .iter()
                .find(|m| m.scope == Some(0) && m.side == Side::Join)
                .unwrap();
            for mark in &forks {
                let point = fork_drop_point(mark);
                let hit = target_at(
                    Some(point),
                    &canvas.frame.slots,
                    Some(NodeId(1)),
                    &DropZones {
                        joins: &forks,
                        runs: &runs,
                    },
                    canvas.frame.top,
                    canvas.frame.bottom,
                    2800.0,
                )
                .unwrap();
                assert_eq!((hit.scope, hit.side), (mark.scope, mark.side));
                let Some(target) = crate::layout::DropTargets::new(&root, Some(1)).canonical(hit)
                else {
                    assert_eq!(mark.scope, Some(1));
                    assert_eq!(mark.side, if mirrored { Side::Split } else { Side::Join });
                    continue; // Tuner is already adjacent to this side of the local group.
                };
                let edited = root
                    .edit_scoped(
                        crate::layout::Edit::Move {
                            id: 1,
                            target: target.card.0,
                            placement: target.side.into(),
                        },
                        target.scope,
                    )
                    .unwrap();
                let expected = if mark.scope == Some(1) {
                    let local = Flow::parallel(vec![n(2), n(5)]);
                    let middle = if mirrored {
                        Flow::series(vec![local, n(1)])
                    } else {
                        Flow::series(vec![n(1), local])
                    };
                    Flow::parallel(vec![n(4), middle, n(3)])
                } else {
                    let rest = Flow::parallel(vec![n(4), n(2), n(5), n(3)]);
                    if mark.side == Side::Split {
                        Flow::series(vec![n(1), rest])
                    } else {
                        Flow::series(vec![rest, n(1)])
                    }
                };
                assert_eq!(edited, expected);
            }
            for mark in canvas.forks.iter().filter(|m| m.scope == Some(1)) {
                assert!(mark.x > outer_split.x && mark.x < outer_join.x);
            }
            let short = canvas
                .frame
                .slots
                .iter()
                .find(|s| s.id == NodeId(4))
                .unwrap();
            assert!((short.x - (outer_split.x + outer_join.x) / 2.0).abs() < 0.01);
        }
    }
}
