# Plugin inspiration and references

The frost nice-* effects are independent approximations inspired by publicly
available descriptions and circuit information. They are not affiliated with,
sponsored, approved or endorsed by the manufacturers of referenced equipment.
Third-party names identify the reference equipment and belong to their respective
owners. Our labels and "inspired by" wording do not constitute trademark
clearance, permission to copy artwork, or a claim of exact electrical/sonic
reproduction. Public availability of a document is not a redistribution license;
we link to drawings/manuals rather than package their images or scans.

## Names and compatibility

| Our displayed name | Inspiration/reference | Saved model index |
|---|---|---|
| Nice Dist / BS808 | Ibanez TS808; the INPUT selector on this and the other buffered boxes is a clean input attenuator (a declared share of the jack at zero ohms, witnessed exact), not a pad: a buffered input gives an L-pad nothing to load | 0 |
| Nice Dist / BS9 | Ibanez TS9 | 1 |
| Nice Dist / SH-1 | BOSS SD-1 | 2 |
| Nice Dist / OH-1 | BOSS OD-1 | 3 |
| Nice Dist / CAT | Pro Co RAT / RAT2 circuit literature | 4 |
| Nice Dist / Clone | Klon Centaur circuit literature; Behringer Centaur control descriptions | 5 in Nice Dist |
| Nice Dist / Small Bluff | Classic American silicon four-transistor fuzz, as described by published third-party circuit analyses: the Electrosmash analysis (live mirror at mas-effects), the Guitar Player 1993 analysis reprinted at Gerald's Guitars, and Big Muff Page's version list with its Electrosmash summaries; our parts and realization, no schematic or art copied | 7 |
| Nice Dist / Shit Face | Classic two-germanium-transistor fuzz, as described by published third-party circuit analyses: Mitchell A. Buchanan's circuit-technology article (Internet Archive), the Electrosmash analysis (Internet Archive), and the General Guitar Gadgets FF5 germanium parts list; our words describe our own model, no schematic or art copied; the INPUT pad selector is a declared anachronism of the modern reissues' kind (a declared 8k2/1k L-pad behind the input capacitor), not a part of the original circuit | 6 |
| Nice Dist / Fizz Tune | Early-1960s Gibson/Maestro Fuzz-Tone FZ1-A, as described by published third-party documents: the inventors' patent US 3,213,181, Coda Effects' bench repair write-up of a 1966 FZ1-A, a traced repair log of a 1962 FZ-1 (Rothstein Guitars), and David Morrin's schematic compilation, whose traced 470k reading this model follows against the patent's printed value; our words describe our own model, no schematic or art copied; the declared germanium device table, cell sag and 1 nF built-in-cable capacitance are declared values, stated as such in our notes; the INPUT pad selector is the same declared anachronism as on Shit Face; unlike the buffered boxes,
these two can load that pad, and each one's real load is what its witnesses
measure | 8 |
| Nice Echo / Tape | Roland RE-201 Space Echo descriptions and service literature | echo_type 0 (default) |
| Nice Echo / Drum | Binson Echorec magnetic-drum/four-head architecture; timings and coloration are independent approximations | echo_type 1 |
| Nice Pi Face | Mu-Tron Bi-Phase manual and service-document notes | unchanged |
| Nice Phase | MXR Phase 90/45 family and Phase 95 switching descriptions | unchanged |
| Nice Wah | General wah/filter methods and documented voice approximations | unchanged |
| Nice Eq | BOSS GE-7 graphic equaliser (1987): control layout, band ladder and range | unchanged |
| Nice Gate | General studio gating method: level detection with an attack/release follower and an output ramp; no specific hardware unit imitated | new plugin |

Nice Echo retains its CLAP/VST3 identities, existing Tape parameter IDs and
bundle filenames. `echo_type` adds Tape (0, the default for old sessions) and
Drum (1). Nice Ecomplex and the separate Nice Clone plugin are retired; old
instances are not automatically migrated. Clone remains model 5 in Nice Dist.
The retired source and historical measurements remain in Git history.

## Distortion family and Clone

These links were already cited by the implementation READMEs:

- [Pedal Parts TS808/TS9 schematic and build notes](https://pedalparts.co.uk/docs/ToobScreamer.pdf):
  buffered signal path and component/output-network differences for BS808/BS9.
- [BYOC overdrive instructions](https://byocelectronics.com/808instructions.pdf):
  supporting construction/component information for the same reference family.
- [BOSS SD-1 service notes, March 1981, hosted by Synfo](https://www.synfo.nl/servicemanuals/Boss/BOSS_SD-1_SERVICE_NOTES.pdf):
  asymmetric clipping and tone-network reference for SH-1.
- [BOSS OD-1 service notes, December 1980, hosted by Synfo](https://www.synfo.nl/servicemanuals/Boss/BOSS_OD-1_SERVICE_NOTES.pdf):
  asymmetric clipping and filtering reference for OH-1.
- [Aion FX Helios legacy RAT2 documentation](https://aionfx.com/app/files/docs/helios_legacy_documentation.pdf):
  circuit topology and nominal values for CAT.
- [Texas Instruments LM110 application note](https://www.ti.com/jp/lit/pdf/snoa684):
  the LM308 comparison information cited by CAT's simplified amplifier model.
- [Martin Chittum's corrected Centaur trace, April 2009, hosted by Aion FX](https://aionfx.com/app/files/schematics/klon-centaur-schematic.png):
  topology/component reference for the project-owned shared Clone DSP.
- [Behringer Centaur quick-start guide, hosted by device.report](https://device.report/m/3c0da66d0014aa9bd88f7b0df9d63e48fb6b2a01470f90098acef8c5f8f544d8.pdf):
  control descriptions/specifications, not evidence of a measured match.
- [Texas Instruments TL072 information](https://www.ti.com/product/TL072):
  nominal amplifier characteristics; not a transistor-level reproduction.
- [Jatin Chowdhury, A Comparison of Virtual Analog Modelling Techniques for Desktop and Embedded Implementations (2020)](https://arxiv.org/abs/2009.02833):
  circuit-modelling context already cited by Nice Clone. A citation does not
  imply incorporation of that paper's implementation or trained models.

The per-plugin READMEs retain component choices, assumptions and historical
benchmarks. No physical-unit calibration or exact sonic match is asserted.
One consequence of that, measured on this machine 2027-01-02 and stated
plainly because players will hit it: the models are not loudness-matched to
each other at equal knob numbers. At the reference knobs (Drive 1.0, Tone
1.0, Level 0.8) a 0.7-volt sine leaves the BS808 at about 0.33 V, the OH-1
at about 0.08 V and the Clone near 1.1 V — spread of the same order as the
real boxes and the Centaur's famous real boost among them. Within any one
model, knob numbers are comparable across the family because the saved
values are the same parameter IDs; across models, level is the ears' and
the OUTPUT pot's work, and the INPUT selector sets each box's drive
sensation from a common volts base.

## Nice Echo

The `nice-echo` implementation already cited:

- [Inside a Space Echo, Red Bull Music Academy, archived 2019 capture](http://web.archive.org/web/20190912173023/https://daily.redbullmusicacademy.com/specials/2016-inside-a-space-echo/):
  the multi-head tape transport and control descriptions.
- [Roland RE-101/RE-201 service manual, existing fdiskc mirror](http://manuals.fdiskc.com/flat/Roland%20RE-101%20&%20RE-201%20Service%20Manual.pdf):
  service/control reference already recorded in the source. This mirror timed
  out during the 2026-11-22 review; availability is not guaranteed.
- [Roland Space Echo overview](https://en.wikipedia.org/wiki/Roland_Space_Echo):
  secondary historical context, not a primary circuit specification.

The saturation, modulation and spring approximations include explicitly chosen
parameters. Source access is not a claim that these algorithms reproduce a
particular unit's measured response.

## Pi Face

The existing implementation notes identify a six-page Bi-Phase owner's manual
and service drawings 77204 sheet D (BD1 BI-PHASOR), 77206 sheet B (power supply),
and an A/B phase-shift drawing. The original notes did not preserve exact URLs
for those service drawings; that provenance gap remains open. We do not invent
a historical download location or claim a newly found document was used before.

[Soundgas's Bi-Phase owner's-manual page](https://soundgas.com/blogs/resources/mutron-biphase-owners-manual)
was located during this review as a public route to the manual identified by the
notes. It is a retrieval aid, not evidence that this was the original host.
Lamp dynamics, headroom and other chosen quantities remain model assumptions.

## Nice Phase and Nice Wah

The existing `nice-phase/TODO.md` source ledger names ElectroSmash, manufacturer
product descriptions, GEOFEX/Wayback, Stinkfoot, Tonepad and secondary reviews.
Some exact historical URLs were not preserved. Public retrieval routes for the
identified material include:

- [ElectroSmash Phase 90 analysis](https://www.electrosmash.com/mxr-phase-90/pedals/delay/mxr-phase-90.html):
  all-pass circuit blocks; the original site has intermittent availability.
- [Dunlop Phase 95 description](https://www.jimdunlop.com/mxr-phase-95/):
  the manufacturer describes two/four-stage and script/modern switching. This
  supports the reference lineage, not our selected sweep/feedback constants.

The `nice-wah/TODO.md` implementation ledger already cites:

- [Robert Bristow-Johnson's Audio EQ Cookbook, MusicDSP mirror](https://www.musicdsp.org/en/latest/Filters/197-rbj-audio-eq-cookbook.html):
  bandpass filter equations.
- [Julius O. Smith III, Physical Audio Signal Processing](https://ccrma.stanford.edu/~jos/pasp/):
  virtual-analog context; automated retrieval was blocked during this review.
- [US3530224A, foot-controlled variable preference circuit](https://patents.google.com/patent/US3530224A):
  historical circuit reference already identified by the notes, not a patent
  clearance opinion.
- Will Pirkle, *Designing Audio Effect Plugins*, second edition (2019):
  the envelope-follower reference already recorded in the notes. This is a
  bibliographic reference, not a claim that the book is freely redistributable.

## Nice Eq (nice-eq)

Nice Eq is an independent graphic equaliser inspired by the control layout of the
1987 **BOSS GE-7**: seven octave-spaced bands from 100 Hz to 6.4 kHz, ±15 dB
each, a ±15 dB output trim, vertical faders with the lowest at the left. The
mode is named `G7` for that machine; the displayed name, the crate name, the
CLAP ID and the VST3 class ID are ours.

The DSP is not a circuit translation. Its sections are Robert Bristow-Johnson's
peaking and shelving biquads at the ladder's nominal frequencies, with chosen
Q values; the GE-7's transistor-buffered op-amp network, its headroom and its
+4 dBu output stage are not modelled and are not claimed. Retrieval routes for
the reference material:

- [Robert Bristow-Johnson's Audio EQ Cookbook, MusicDSP mirror](https://www.musicdsp.org/en/latest/Filters/197-rbj-audio-eq-cookbook.html):
  the actual equations the filter coefficients come from.
- [BOSS GE-7 service notes, hosted by Synfo](https://www.synfo.nl/servicemanuals/Boss/BOSS_GE-7_SERVICE_NOTES.pdf):
  a public route to the reference unit, listed here the way the SD-1 and OD-1
  service notes are listed above. It is the manufacturer's document about a
  machine; it was not read part by part to derive these coefficients, and its
  existence is not evidence of a measured match.
- The band ladder itself — 100 Hz … 6.4 kHz by octaves at ±15 dB — is the
  published specification of the unit, the same figures a retailer or manual
  restates.

A redrawn GE-7 circuit schematic was also read while choosing the ladder and the
drag directions; it is a hobbyist's drawing by an individual, not a
manufacturer's document, and it is not redistributed here. What it said, where
it disagrees with the published specification, and what it could not say — it
contains no panel geometry at all — are recorded in `nice-eq/DECISIONS.md`.
No artwork, logo, panel graphics or trade dress of any manufacturer is copied or
reproduced; the fader row's arrangement follows the widely seen photographs of
such units rather than any drawing.

## Nice Echo / Drum

Drum is an independently written approximation of an Echorec-style valve/drum
signal path. References: [Effectrode's T7E technical explanation](https://www.effectrode.com/knowledge-base/binson-echorec-schematic/),
the [Binson Echorec manual (PDF, hosted by Effectrode)](https://www.effectrode.com/wp-content/uploads/2018/08/binson_echorec_manual.pdf),
and [T-Rex's Echorec description](https://www.t-rex-effects.com/binson-echorec).
These links are references, not licences to reproduce their contents.
No Effectrode article text, schematic images, scans, photographs, page layout
or code is redistributed. Our source and documentation describe our own model.

The model uses four equally spaced taps, independent head selection, reduced-order
ECC83 input/output load-line models, an approximate record valve and an original green level-eye drawing. The speed extension,
tube-law fit, voltage calibration, component equivalents and display calibration are declared
choices in `nice-echo/README.md`; they are not claims of measured circuit or
hardware equivalence. Echorec is the drum reference, not an Echoplex tape unit.
The retired Ecomplex single-head delay was not an Echorec model.

## Distribution

Release packages include this file as `PLUGIN-INSPIRATION.md` and the companion
`NON-AFFILIATION.txt`. Those statements supplement, and do not replace, software
licenses, copyright notices, or third-party source-availability obligations.
