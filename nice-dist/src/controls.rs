//! Saved circuit selection, and the input-sensitivity selection the
//! sixties boxes offer beside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    #[default]
    Bs808 = 0,
    Bs9 = 1,
    Sh1 = 2,
    Oh1 = 3,
    Cat = 4,
    Clone = 5,
    // 6 is the Fuzz Face model's reserved slot, now filled; 7 arrived with
    // the silicon fuzz, and 8 with the Fuzz-Tone that waited for it.
    Face = 6,
    Muff = 7,
    Fz1 = 8,
}
impl Variant {
    pub const ALL: [Self; 9] = [
        Self::Bs808,
        Self::Bs9,
        Self::Oh1,
        Self::Sh1,
        Self::Cat,
        Self::Face,
        Self::Muff,
        Self::Fz1,
        Self::Clone,
    ];
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Bs9,
            2 => Self::Sh1,
            3 => Self::Oh1,
            4 => Self::Cat,
            5 => Self::Clone,
            6 => Self::Face,
            7 => Self::Muff,
            8 => Self::Fz1,
            _ => Self::Bs808,
        }
    }
    pub fn index(self) -> i32 {
        self as i32
    }
    pub fn from_number(number: u32) -> Self {
        match number {
            2 => Self::Bs9,
            3 => Self::Sh1,
            4 => Self::Oh1,
            5 => Self::Cat,
            6 => Self::Clone,
            7 => Self::Face,
            8 => Self::Muff,
            9 => Self::Fz1,
            _ => Self::Bs808,
        }
    }
    pub fn number(self) -> u32 {
        self.index() as u32 + 1
    }
    pub fn inspiration(self) -> &'static str {
        match self {
            Self::Bs808 => "Ibanez TS808",
            Self::Bs9 => "Ibanez TS9",
            Self::Sh1 => "BOSS SD-1",
            Self::Oh1 => "BOSS OD-1",
            Self::Cat => "Pro Co RAT",
            Self::Clone => "Klon Centaur",
            Self::Face => "Dallas-Arbiter Fuzz Face",
            Self::Muff => "Electro-Harmonix Big Muff Pi",
            Self::Fz1 => "Gibson/Maestro Fuzz-Tone FZ1-A",
        }
    }
    /// Whether the model's netlist has the pad wired in front of its input
    /// capacitor. Only the two boxes built for a bare pickup have it — the
    /// routing is `Circuit::new`'s, and it hands `pad` to `Face` and `Fz1`
    /// and to nobody else — so only those two wear the INPUT field; on every
    /// other circuit the field would answer nothing, and a control that
    /// answers nothing is a message, not a control. The saved choice lives
    /// on regardless: walking to a germanium box brings the position back.
    pub fn wires_pad(self) -> bool {
        matches!(self, Self::Face | Self::Fz1)
    }
    /// Whether the model is documented in two transistor tables and so has
    /// a build to choose. Only the Face is: the fuzz-faces doc carries the
    /// first-release germanium teardown and the published silicon reprint
    /// of the same netlist, both witnessed; every other model is one
    /// circuit, one table, no choice to show.
    pub fn shows_build(self) -> bool {
        matches!(self, Self::Face)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Bs808 => "BS808",
            Self::Bs9 => "BS9",
            Self::Sh1 => "SH-1",
            Self::Oh1 => "OH-1",
            Self::Cat => "CAT",
            Self::Clone => "Clone",
            Self::Face => "Shit Face",
            Self::Muff => "Small Bluff",
            Self::Fz1 => "Fizz Tune",
        }
    }
}

impl Variant {
    /// Accept historical host text without changing stored numeric model values.
    pub fn parse_label(text: &str) -> Option<Self> {
        let text = text.trim();
        Self::ALL
            .into_iter()
            .find(|mode| mode.label().eq_ignore_ascii_case(text))
            .or_else(|| {
                [
                    ("TS808", Self::Bs808),
                    ("TS9", Self::Bs9),
                    ("SD-1", Self::Sh1),
                    ("OD-1", Self::Oh1),
                    ("RAT", Self::Cat),
                    // The label this model wore until it was shortened for the
                    // panel's field; a host or a settings file written then
                    // still names the same circuit.
                    ("Nice Clone", Self::Clone),
                ]
                .into_iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(text))
                .map(|(_, mode)| mode)
            })
    }
}
/// What feeds the box: a guitar straight in, the same guitar through the
/// sensitivity switch the modern reissues of the sixties fuzzes carry, or
/// one of two clean cuts. The pad is wired into the boxes that were
/// designed for a bare pickup; every circuit that does not wire it in
/// reads `Guitar` and behaves exactly as if the selector did not exist.
/// The pad itself is declared, not period: an 8k2 series, 1k shunt L-pad
/// in front of the input capacitor, about −30 dB into the germanium boxes'
/// published low input impedance, lifting the jack's load to roughly
/// 8.5 kΩ. The two cuts are that dimming's own two numbers delivered
/// without its resistors: fixed shares at zero output impedance — a
/// ninth, the bare divider's own ratio, and a twenty-seventh, the pad's
/// measured dim into the Face's input at the mids. A line level entering
/// a box scaled for a pickup can pay for its headroom in the divider's
/// resistors — and in the solver's iterations, because 891 ohms make the
/// base's exponential modulate its own drive — or in one multiplication,
/// which is what a cut is; the witnesses measure the shares as exact.
#[allow(clippy::enum_variant_names)]
// `Pad::Pad` is the switch's own word, not a stutter: the
// selector is named for the position the historical boxes print on their panels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pad {
    #[default]
    Guitar = 0,
    /// The historical switch itself keeps the number a saved file knows.
    Pad = 1,
    /// One ninth of the jack, behind no resistance at all: −19 dB.
    Cut19 = 2,
    /// One twenty-seventh, likewise: −29 dB, the pad's measured dim.
    Cut29 = 3,
}
impl Pad {
    /// The dropdown's order — the dimmings first, the pad's own resistors
    /// last. A saved file or a host names the discriminant, never a row,
    /// so `Pad` keeps its historical 1 while the row it wears is its
    /// position in this table.
    pub const ALL: [Self; 4] = [Self::Guitar, Self::Cut19, Self::Cut29, Self::Pad];
    pub fn index(self) -> i32 {
        self as i32
    }
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Pad,
            2 => Self::Cut19,
            3 => Self::Cut29,
            _ => Self::Guitar,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Guitar => "0 dB",
            Self::Cut19 => "\u{2212}19 dB",
            Self::Cut29 => "\u{2212}29 dB",
            Self::Pad => "PAD",
        }
    }
    /// Accept historical host text without changing stored numeric ids:
    /// the direct position wore the word `GUITAR` until the dropdown
    /// began speaking decibels, and a host that carries enum text in
    /// plain bytes never round-trips a U+2212 minus.
    pub fn parse_label(text: &str) -> Option<Self> {
        let text = text.trim();
        Self::ALL
            .into_iter()
            .find(|pad| pad.label().eq_ignore_ascii_case(text))
            .or_else(|| {
                [
                    ("GUITAR", Self::Guitar),
                    ("-19 dB", Self::Cut19),
                    ("-29 dB", Self::Cut29),
                ]
                .into_iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(text))
                .map(|(_, pad)| pad)
            })
    }
}

/// Which transistor table the Face wears: the first-release germanium
/// teardown's parts, or the published silicon reprint of the same netlist
/// (330 Ω collector tap, the house nominal silicon junction at the
/// silicon output transistor's published high β, 100 nF stock output
/// capacitor). The two tables and the witness that holds them to the same
/// bias and asymmetry rules live in the Face module and the fuzz-faces
/// doc; this is the pick of which one the box runs on. Every other model
/// is one circuit with one table and never reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Build {
    #[default]
    Germanium = 0,
    Silicon = 1,
}
impl Build {
    pub const ALL: [Self; 2] = [Self::Germanium, Self::Silicon];
    pub fn index(self) -> i32 {
        self as i32
    }
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Silicon,
            _ => Self::Germanium,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Germanium => "GERMANIUM",
            Self::Silicon => "SILICON",
        }
    }
}

#[cfg(test)]
mod naming_tests {
    use super::*;
    #[test]
    fn renamed_models_keep_numeric_ids_and_accept_old_host_text() {
        for (old, label, index) in [
            ("TS808", "BS808", 0),
            ("TS9", "BS9", 1),
            ("SD-1", "SH-1", 2),
            ("OD-1", "OH-1", 3),
            ("RAT", "CAT", 4),
            ("Nice Clone", "Clone", 5),
            // A model added later, tested the same way: its number is the
            // saved one, and there is no old name to keep accepting.
            ("Small Bluff", "Small Bluff", 7),
            ("Shit Face", "Shit Face", 6),
            ("Fizz Tune", "Fizz Tune", 8),
        ] {
            let model = Variant::from_index(index);
            assert_eq!(model.label(), label);
            assert_eq!(Variant::parse_label(old), Some(model));
            assert_eq!(Variant::parse_label(label), Some(model));
            assert_eq!(Variant::from_number(index as u32 + 1), model);
        }
        assert_eq!(Variant::parse_label("unknown"), None);
    }

    #[test]
    fn pad_positions_keep_their_saved_numbers_and_speak_decibels() {
        // The two cuts arrived after settings files and host state did,
        // so the historical pair keeps its numbers and only the words
        // moved: a file that saved 1 still means the L-pad, a file that
        // saved 2 means the clean ninth, and a number past the table is
        // still clamped to the direct position. The dropdown's row order
        // is `ALL`'s, not this table's, and the panel reads it there.
        for (pad, index) in [
            (Pad::Guitar, 0),
            (Pad::Pad, 1),
            (Pad::Cut19, 2),
            (Pad::Cut29, 3),
        ] {
            assert_eq!(pad.index(), index);
            assert_eq!(Pad::from_index(index), pad);
            assert_eq!(Pad::parse_label(pad.label()), Some(pad));
        }
        assert_eq!(Pad::from_index(9), Pad::Guitar);
        assert_eq!(Pad::ALL, [Pad::Guitar, Pad::Cut19, Pad::Cut29, Pad::Pad]);
        assert_eq!(Pad::parse_label("GUITAR"), Some(Pad::Guitar));
        assert_eq!(Pad::parse_label("-19 dB"), Some(Pad::Cut19));
        assert_eq!(Pad::parse_label("\u{2212}29 dB"), Some(Pad::Cut29));
        assert_eq!(Pad::parse_label("unknown"), None);
    }
}
