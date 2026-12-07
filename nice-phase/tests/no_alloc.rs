//! The audio thread's contract with the allocator: a block of processing
//! allocates nothing, ever.
//!
//! Isolated from nice-plug's debug allocator, as in nice-wah's and
//! nice-nam's RT tests: a test binary that linked `nice_plug` (with
//! `assert_process_allocs`) would carry two global allocator declarations
//! — its disabler and `allocation_counter`'s counter — and rustc refuses
//! the pair outright. So this binary includes the DSP source as a module
//! of its own and measures against nothing but the filter.
//!
//! No platform `cfg`, whatever the file's shape suggests. nice-nam gates its
//! RT tests off Windows because the NAM engine behind *that* DSP has no
//! Windows build; the wah's copy had it for no reason at all, and this file
//! inherited it from the wah a day later. Nothing here earns it:
//! the counter is a plain `#[global_allocator]` over `System`, and four
//! first-order allpasses are the same arithmetic on every target. With the
//! line in place this binary reported `running 0 tests` on the platform the
//! plugin actually gets built on; the witnesses now measure zero on MSVC too.
// This binary sees only the slice of the filter it measures; the rest of
// `impl Phase` — the reset, the editor's readout — has no caller here.
#[allow(dead_code)]
#[path = "../src/dsp.rs"]
mod dsp;

use dsp::*;

#[test]
fn a_block_costs_nothing_to_the_allocator() {
    for (index, stages) in STAGES.iter().enumerate() {
        // Every position, and the switch closed on half of them: the tap and
        // the feedback wire are the two things a block's arithmetic differs
        // over, and both are measured here. The two curve switches ride along,
        // alternated with the rest, because the blends they drive are the newest
        // arithmetic inside the sample loop.
        let controls = Controls {
            mode: index as f32,
            feedback: index % 2 != 0,
            shape: LfoShape::from_index(index as i32),
            law: SweepLaw::from_index(index as i32),
            ..Controls::default()
        };
        let mut phaser = Phase::new(48_000.0, &controls);
        let input = [0.25f32; BLOCK];
        let mut mono = [0.0f32; BLOCK];
        // The first block through any filter is the one that used to be
        // allowed to prepare coefficients; measure after that, the way a
        // host's real blocks arrive.
        phaser.process_mono(&controls, &input, &mut mono);
        let counted = allocation_counter::measure(|| {
            for _ in 0..64 {
                phaser.process_mono(&controls, &input, &mut mono);
            }
        });
        assert_eq!(counted.count_total, 0, "{stages} stages allocates");
    }
}

/// Automation is the other thing that happens on the audio thread: the
/// controls change between blocks, and that path must not allocate
/// either. The mode parameter walks its whole list mid-block — the
/// stage crossfade's `Vec`-shaped temptation — the switch flips across
/// it, and every knob sweeps while it is at it.
#[test]
fn moving_the_controls_costs_nothing_either() {
    let mut controls = Controls::default();
    let mut phaser = Phase::new(48_000.0, &controls);
    let input = [0.25f32; BLOCK];
    let mut output = [0.0f32; BLOCK];
    let counted = allocation_counter::measure(|| {
        for i in 0..256 {
            // Walk the fractional part of the selector continuously, jumping
            // whole positions every sixteen blocks: the slewing path sees
            // both a mid-crossfade block and a settings jump.
            controls.mode = (i / 16) as f32 % STAGES.len() as f32 + (i % 16) as f32 / 32.0;
            // And the switch open and closed once an eighth of the way
            // through: a wire being wired in is a slew like any other, and
            // a slew must not reach for the allocator. The two curve switches
            // follow the same rhythm, since each drives a blend of its own.
            controls.feedback = (i / 32) % 2 != 0;
            controls.shape = LfoShape::from_index(i / 64);
            controls.law = SweepLaw::from_index(i / 96);
            controls.speed = 0.1 + (i % 40) as f32 * 0.5;
            controls.depth = (i % 16) as f32 / 15.0;
            controls.mix = 1.0 - (i % 16) as f32 / 15.0;
            controls.gain_db = (i % 9) as f32 - 4.0;
            phaser.process_mono(&controls, &input, &mut output);
        }
    });
    assert_eq!(counted.count_total, 0, "automation allocates");
}
