# Nice plugin test automation plan

Start with an end-to-end fixture that loads freshly built CLAP bundles and
drives a generated signal through **outer Nice Rack → inner Nice Rack → output
buffer**. Use an isolated temporary settings directory. Begin with a known
pass-through chain, then add a Nice effect with a predictable response.

- **Audio and metering.** Feed silence, a sine wave at a known level, and an
  impulse. Check output samples within a stated tolerance, channel routing,
  peak and RMS readings, and meter decay after the input stops. Exercise an
  irregular block size as well as a fixed one.
- **DSP accounting.** Use a controlled clock or inject timing samples at the
  meter boundary. For the same audio block, the outer Rack's time for the inner
  Rack should include the inner processing and routing overhead. Check that
  32 samples at 48 kHz gives a budget of about 0.67 ms and that changing the
  GUI refresh rate leaves that budget alone. Benchmark real processing
  separately and report timing distributions. Exact wall-clock thresholds
  are unsuitable for a shared runner.
- **Meter visualization.** Feed known budget fractions into the real UI.
  Check draw geometry for a quarter-width bar at 25%, accumulated upstream
  work, overload marker timing, and clipping. Drive editor reports at different
  rates and check that nested render work reaches the outer Rack once. Use
  screenshots at a few fixed sizes to catch overlap and truncation.
- **Native editor lifecycle.** On a logged-in Mac, open Tuner's full editor
  inside the nested Rack. Verify that the native window opens and closes, that
  left-edge, right-edge, and corner drags preserve its aspect ratio, and that
  tooltips stay hidden during a drag. Confirm that the nested editor leaves the
  standalone settings file untouched. Keep app activation, fullscreen switching,
  and the native resize cursor in the manual smoke test until the desktop
  automation proves reliable.

Run the generated-audio, accounting, and draw-geometry checks without physical
devices. Keep a separate Core Audio smoke test for microphone permission,
device routing, clock correction, and dropouts. Generated audio cannot verify
those hardware behaviors.

The [Rack validation notes](../nice-rack/README.md#validation) list existing
tests that can serve as starting points. This page is a plan for future tests.
