//! The audio thread's contract with the allocator: a block of processing
//! allocates nothing, ever.
//!
//! Isolated from nice-plug's debug allocator, as in nice-wah's twin: a test
//! binary that linked `nice_plug` (with `assert_process_allocs`) would carry
//! two global allocator declarations — its disabler and `allocation_counter`'s
//! counter — and rustc refuses the pair outright. So this binary includes the
//! DSP source as a module of its own and measures against nothing but the
//! door.
// This binary sees only the slice of the gate it measures; the rest of
// `impl Gate` — the reset, the editor's readouts — has no caller here.
#[allow(dead_code)]
#[path = "../src/dsp.rs"]
mod dsp;

use dsp::*;

#[test]
fn a_block_costs_nothing_to_the_allocator() {
    let controls = Controls {
        threshold_db: -50.0,
        release_ms: 20.0,
    };
    let mut gate = Gate::new(48_000.0, &controls);
    let input = [0.25f32; BLOCK];
    let quiet = [0.0f32; BLOCK];
    let mut left = [0.0f32; BLOCK];
    let mut right = [0.0f32; BLOCK];
    // The first block through any gate is the one that used to be allowed
    // to prepare something; measure after that, the way a host's real
    // blocks arrive. Measure both doors: open and falling, since the fall
    // is the branch a host spends its noise gates in.
    let loud = [&input[..], &input[..]];
    let mut outs: [&mut [f32]; 2] = [&mut left, &mut right];
    gate.process(&controls, &loud, &mut outs);
    let counted = allocation_counter::measure(|| {
        for _ in 0..64 {
            gate.process(&controls, &loud, &mut outs);
        }
    });
    assert_eq!(
        counted.count_total, 0,
        "the open door allocates {counted:?} on the audio thread"
    );
    let quiet_channels = [&quiet[..], &quiet[..]];
    let counted = allocation_counter::measure(|| {
        for _ in 0..64 {
            gate.process(&controls, &quiet_channels, &mut outs);
        }
    });
    assert_eq!(
        counted.count_total, 0,
        "the falling door allocates {counted:?} on the audio thread"
    );
}
