//! Safe GUI parameter access shared by the Nice panels. History, persistence,
//! control identity and DSP ownership remain with the application.
use nice_plug::{
    context::gui::GuiContext,
    prelude::{BoolParam, FloatParam, IntParam, IntRange, Param},
};

/// The safe automation operations a control needs. Generic methods preserve the
/// parameter's type; tests can observe ordering without implementing unsafe host
/// callbacks or loading a native plugin.
pub trait Automation {
    fn begin<P: Param>(&self, param: &P);
    fn write<P: Param>(&self, param: &P, value: P::Plain);
    fn end<P: Param>(&self, param: &P);
}
impl Automation for GuiContext {
    fn begin<P: Param>(&self, param: &P) {
        self.param_setter().begin_set_parameter(param);
    }
    fn write<P: Param>(&self, param: &P, value: P::Plain) {
        self.param_setter().set_parameter(param, value);
    }
    fn end<P: Param>(&self, param: &P) {
        self.param_setter().end_set_parameter(param);
    }
}

/// Constrain a UI value using the existing panel policy. Float writes preserve
/// continuous range arithmetic; they do not add step-size snapping.
pub trait ControlParam: Param {
    fn constrain(&self, value: Self::Plain) -> Self::Plain;
}
impl ControlParam for FloatParam {
    fn constrain(&self, value: f32) -> f32 {
        self.range()
            .unnormalize(self.range().normalize(value).clamp(0.0, 1.0))
    }
}
impl ControlParam for IntParam {
    fn constrain(&self, value: i32) -> i32 {
        let (min, max) = int_bounds(self);
        value.clamp(min, max)
    }
}
impl ControlParam for BoolParam {
    fn constrain(&self, value: bool) -> bool {
        value
    }
}

/// The underlying integer limits, independent of range direction.
pub fn int_bounds(param: &IntParam) -> (i32, i32) {
    let mut range = param.range();
    loop {
        match range {
            IntRange::Linear { min, max } => return (min, max),
            IntRange::Reversed(inner) => range = *inner,
        }
    }
}

/// Standalone cells are authoritative without a host. Hosted controls read the
/// parameter, including modulation, and do not consult a possibly stale mirror.
pub fn value<P: Param>(param: &P, standalone: bool, shared: impl FnOnce() -> P::Plain) -> P::Plain {
    if standalone {
        shared()
    } else {
        param.modulated_plain_value()
    }
}

pub fn begin<P: Param, H: Automation>(host: Option<&H>, param: &P) {
    if let Some(host) = host {
        host.begin(param);
    }
}
pub fn end<P: Param, H: Automation>(host: Option<&H>, param: &P) {
    if let Some(host) = host {
        host.end(param);
    }
}

/// Publish a value already prepared by the caller. Used where a control has
/// its own conversion, such as Phase's stepped float mode selector.
pub fn write_plain<P: Param, H: Automation>(
    host: Option<&H>,
    param: &P,
    value: P::Plain,
    publish: impl FnOnce(P::Plain),
) -> P::Plain
where
    P::Plain: Copy,
{
    if let Some(host) = host {
        host.write(param, value);
    }
    publish(value);
    value
}

/// Update within a caller-owned gesture, then mirror the exact constrained
/// value. This never opens/closes an automation gesture per drag frame.
pub fn write<P: ControlParam, H: Automation>(
    host: Option<&H>,
    param: &P,
    value: P::Plain,
    publish: impl FnOnce(P::Plain),
) -> P::Plain
where
    P::Plain: Copy,
{
    write_plain(host, param, param.constrain(value), publish)
}

/// One-shot edit: begin, write, publish the shared value, end. The guard also
/// closes the gesture if publishing unwinds. A drag uses begin/write/end across
/// its frames instead; a wheel notch or replay uses this complete operation.
pub fn set<P: ControlParam, H: Automation>(
    host: Option<&H>,
    param: &P,
    value: P::Plain,
    publish: impl FnOnce(P::Plain),
) -> P::Plain
where
    P::Plain: Copy,
{
    set_plain(host, param, param.constrain(value), publish)
}

/// Complete a one-shot gesture using an already prepared value. Applications
/// with a specialized conversion can preserve it without duplicating automation.
pub fn set_plain<P: Param, H: Automation>(
    host: Option<&H>,
    param: &P,
    value: P::Plain,
    publish: impl FnOnce(P::Plain),
) -> P::Plain
where
    P::Plain: Copy,
{
    let _gesture = Gesture::new(host, param);
    write_plain(host, param, value, publish)
}

struct Gesture<'a, P: Param, H: Automation> {
    host: Option<&'a H>,
    param: &'a P,
}
impl<'a, P: Param, H: Automation> Gesture<'a, P, H> {
    fn new(host: Option<&'a H>, param: &'a P) -> Self {
        begin(host, param);
        Self { host, param }
    }
}
impl<P: Param, H: Automation> Drop for Gesture<'_, P, H> {
    fn drop(&mut self) {
        end(self.host, self.param);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nice_plug::prelude::FloatRange;
    use std::cell::{Cell, RefCell};
    #[derive(Debug, PartialEq)]
    enum Event {
        Begin,
        Write(f32),
        Publish,
        End,
    }
    #[derive(Default)]
    struct Host(RefCell<Vec<Event>>);
    impl Automation for Host {
        fn begin<P: Param>(&self, _: &P) {
            self.0.borrow_mut().push(Event::Begin);
        }
        fn write<P: Param>(&self, p: &P, v: P::Plain) {
            self.0
                .borrow_mut()
                .push(Event::Write(p.preview_normalized(v)));
        }
        fn end<P: Param>(&self, _: &P) {
            self.0.borrow_mut().push(Event::End);
        }
    }
    fn gain() -> FloatParam {
        FloatParam::new("gain", 0.25, FloatRange::Linear { min: 0.0, max: 1.0 })
    }

    #[test]
    fn hosted_reads_ignore_the_shared_mirror() {
        assert_eq!(value(&gain(), false, || panic!("stale mirror read")), 0.25);
        assert_eq!(value(&gain(), true, || 0.75), 0.75);
    }
    #[test]
    fn one_shot_updates_the_mirror_before_ending_automation() {
        let host = Host::default();
        let cell = Cell::new(0.0);
        let result = set(Some(&host), &gain(), 2.0, |v| {
            cell.set(v);
            host.0.borrow_mut().push(Event::Publish);
        });
        assert_eq!(result, 1.0);
        assert_eq!(cell.get(), 1.0);
        assert_eq!(
            *host.0.borrow(),
            [Event::Begin, Event::Write(1.0), Event::Publish, Event::End]
        );
    }
    #[test]
    fn a_drag_keeps_one_gesture_across_multiple_writes() {
        let host = Host::default();
        let param = gain();
        begin(Some(&host), &param);
        write(Some(&host), &param, 0.5, |_| {});
        write(Some(&host), &param, 0.75, |_| {});
        end(Some(&host), &param);
        assert_eq!(
            *host.0.borrow(),
            [
                Event::Begin,
                Event::Write(0.5),
                Event::Write(0.75),
                Event::End
            ]
        );
    }
    #[test]
    fn standalone_writes_and_integer_limits_use_the_same_path() {
        let param = IntParam::new("mode", 2, IntRange::Linear { min: 0, max: 4 });
        let cell = Cell::new(2);
        assert_eq!(set::<_, GuiContext>(None, &param, 99, |v| cell.set(v)), 4);
        assert_eq!(cell.get(), 4);
        assert_eq!(write::<_, GuiContext>(None, &param, -9, |v| cell.set(v)), 0);
    }
    #[test]
    fn float_step_sizes_do_not_change_continuous_panel_writes() {
        let param = gain().with_step_size(0.1);
        assert_eq!(write::<_, GuiContext>(None, &param, 0.26, |_| {}), 0.26);
    }
    #[test]
    fn adapters_can_preserve_deferred_mirror_publication() {
        let host = Host::default();
        set(Some(&host), &gain(), 0.5, |_| {});
        host.0.borrow_mut().push(Event::Publish);
        assert_eq!(
            *host.0.borrow(),
            [Event::Begin, Event::Write(0.5), Event::End, Event::Publish]
        );
    }

    #[test]
    fn reversed_integer_ranges_keep_their_original_limits() {
        const LINEAR: IntRange = IntRange::Linear { min: -3, max: 7 };
        const REVERSE: IntRange = IntRange::Reversed(&LINEAR);
        const TWICE: IntRange = IntRange::Reversed(&REVERSE);
        const THRICE: IntRange = IntRange::Reversed(&TWICE);
        let param = IntParam::new("mode", 0, THRICE);
        assert_eq!(int_bounds(&param), (-3, 7));
        assert_eq!(set::<_, GuiContext>(None, &param, 99, |_| {}), 7);
        assert_eq!(set::<_, GuiContext>(None, &param, -99, |_| {}), -3);
    }

    #[test]
    fn boolean_controls_follow_the_same_host_publication_order() {
        let host = Host::default();
        let param = BoolParam::new("mute", false);
        let cell = Cell::new(false);
        set(Some(&host), &param, true, |v| {
            cell.set(v);
            host.0.borrow_mut().push(Event::Publish);
        });
        assert!(cell.get());
        assert_eq!(
            *host.0.borrow(),
            [Event::Begin, Event::Write(1.0), Event::Publish, Event::End]
        );
    }

    #[test]
    fn unwinding_a_one_shot_still_ends_the_host_gesture() {
        let host = Host::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            set(Some(&host), &gain(), 0.5, |_| panic!("publication failed"));
        }));
        assert!(result.is_err());
        assert_eq!(
            *host.0.borrow(),
            [Event::Begin, Event::Write(0.5), Event::End]
        );
    }
}
