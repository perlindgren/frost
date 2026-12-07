//! Reproduce the shipped stage models and whole-Drum oversampling spectra.
//! cargo run -p nice-echo --release --example drum_analysis -- target/drum-analysis
#[allow(dead_code)]
#[path = "../src/dsp.rs"]
mod dsp;
use dsp::drum_amplifiers::{
    Amplifiers, INPUT_FS_V, InputCircuit, OUTPUT_GRID_FS_V, OutputCircuit, SUPPLY_V, grid_current,
    input_grid_bias, plate_current,
};
use std::{
    f64::consts::TAU,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .unwrap_or_else(|| "target/drum-analysis".into()),
    );
    fs::create_dir_all(&directory)?;
    operating_point_check(&directory)?;
    grid_bias_analysis(&directory)?;
    input_model_analysis(&directory)?;
    let input = InputCircuit::default();
    let output = OutputCircuit::default();
    let summary = format!(
        "Reduced-order ECC83 predictions; not hardware measurements.\nInput: grid DC {:.6} V, plate DC {:.6} V, gain {:.6} V/V ({:.4} dB)\nOutput: cathode DC {:.6} V, grid DC {:.6} V, gain {:.6} V/V ({:.4} dB)\nCalibration: input {:.2} Vpk/FS, follower grid {:.2} Vpk/FS.\nSource output annotation 150 V is not reproduced by this model under the 160 V supply assumption.\n",
        input.grid_q,
        input.plate_q,
        input.gain,
        20.0 * input.gain.abs().log10(),
        output.cathode_q,
        output.grid_q,
        output.gain,
        20.0 * output.gain.log10(),
        INPUT_FS_V,
        OUTPUT_GRID_FS_V
    );
    print!("{summary}");
    fs::write(directory.join("summary.txt"), summary)?;
    let mut csv = BufWriter::new(File::create(directory.join("transfer.csv"))?);
    writeln!(
        csv,
        "input_grid_v,input_plate_ac_v,output_grid_v,output_cathode_ac_v"
    )?;
    for i in 0..=600 {
        let a = -3.0 + i as f64 / 100.0;
        let b = -100.0 + i as f64 / 3.0;
        writeln!(csv, "{a},{},{b},{}", input.transfer(a), output.transfer(b))?;
    }

    let rate = 192_000.0;
    let mut csv = BufWriter::new(File::create(directory.join("response.csv"))?);
    writeln!(
        csv,
        "frequency_hz,input_db,output_db,input_phase_deg,output_phase_deg"
    )?;
    for i in 0..48 {
        let requested = 5.0 * 4000.0f64.powf(i as f64 / 47.0);
        let period = (rate / requested).round() as usize;
        let frequency = rate / period as f64;
        let mut amps = Amplifiers::default();
        amps.set_rate(rate);
        let warm = rate as usize / 2;
        for n in 0..warm {
            let x = (TAU * frequency * n as f64 / rate).sin() * 1e-3;
            amps.input_tick(x);
            amps.output_tick(x);
        }
        let count = period * 16;
        let mut s = [0.0; 4];
        for n in 0..count {
            let phase = TAU * frequency * (n + warm) as f64 / rate;
            let x = phase.sin() * 1e-3;
            let a = amps.input_tick(x) * input.gain;
            let b = amps.output_tick(x);
            s[0] += a * phase.sin();
            s[1] += a * phase.cos();
            s[2] += b * phase.sin();
            s[3] += b * phase.cos();
        }
        let mag = |a: f64, b: f64| 20.0 * (2.0 * a.hypot(b) / count as f64 / 1e-3).log10();
        writeln!(
            csv,
            "{frequency},{},{},{},{}",
            mag(s[0], s[1]),
            mag(s[2], s[3]),
            s[1].atan2(s[0]).to_degrees(),
            s[3].atan2(s[2]).to_degrees()
        )?;
    }
    let mut csv = BufWriter::new(File::create(directory.join("distortion.csv"))?);
    writeln!(csv, "stage,grid_vpk,output_vpk,thd_percent,h2_dbc,h3_dbc")?;
    for stage in 0..2 {
        for step in 0..24 {
            let amplitude = if stage == 0 {
                0.001 * 3000.0f64.powf(step as f64 / 23.0)
            } else {
                0.05 * 2000.0f64.powf(step as f64 / 23.0)
            };
            let mut amps = Amplifiers::default();
            amps.set_rate(rate);
            let mut process = |x| {
                if stage == 0 {
                    amps.input_tick(x / INPUT_FS_V) * input.gain * INPUT_FS_V
                } else {
                    amps.output_tick(x / OUTPUT_GRID_FS_V) * OUTPUT_GRID_FS_V
                }
            };
            let wave: Vec<_> = (0..192)
                .map(|n| (TAU * n as f64 / 192.0).sin() * amplitude)
                .collect();
            for n in 0..96_000 {
                process(wave[n % 192]);
            }
            let mut real = [0.0f64; 10];
            let mut imag = [0.0f64; 10];
            let count = 192 * 32;
            for n in 0..count {
                let y = process(wave[n % 192]);
                for h in 1..=10 {
                    let phase = TAU * (n % 192) as f64 / 192.0 * h as f64;
                    real[h - 1] += y * phase.cos();
                    imag[h - 1] += y * phase.sin();
                }
            }
            let harmonics: Vec<_> = real
                .iter()
                .zip(imag)
                .map(|(a, b)| 2.0 * a.hypot(b) / count as f64)
                .collect();
            let thd =
                harmonics[1..].iter().map(|x| x * x).sum::<f64>().sqrt() / harmonics[0] * 100.0;
            writeln!(
                csv,
                "{stage},{amplitude},{},{thd},{},{}",
                harmonics[0],
                20.0 * (harmonics[1] / harmonics[0]).max(1e-15).log10(),
                20.0 * (harmonics[2] / harmonics[0]).max(1e-15).log10()
            )?;
        }
    }
    let mut rendered: Vec<Vec<f32>> = Vec::new();
    for mode in 0..4 {
        let mut c = dsp::Controls {
            echo_type: 1,
            ..Default::default()
        };
        c.drum.oversampling = mode;
        c.drum.heads = 0;
        c.drum.selector = 0;
        let mut engine = dsp::Echo::new(48_000.0, &c);
        let mut samples = Vec::new();
        for block in 0..384 {
            let input = std::array::from_fn::<_, 64, _>(|i| {
                (TAU * 13500.0 * (block * 64 + i) as f64 / 48_000.0).sin() as f32 * 0.9
            });
            let mut output = [0.0; 64];
            engine.process_mono(&c, &input, &mut output);
            if block >= 256 {
                samples.extend_from_slice(&output);
            }
        }
        rendered.push(samples);
    }
    let mut csv = BufWriter::new(File::create(directory.join("oversampling.csv"))?);
    writeln!(csv, "sample,off,x2,x4,x8")?;
    for n in 0..rendered[0].len() {
        writeln!(
            csv,
            "{n},{},{},{},{}",
            rendered[0][n], rendered[1][n], rendered[2][n], rendered[3][n]
        )?;
    }
    Ok(())
}

/// Diagnostics, not a retuning of the production circuit to match annotations.
fn operating_point_check(directory: &std::path::Path) -> std::io::Result<()> {
    let input_plate = 80.0;
    let input_required = (SUPPLY_V - input_plate) / 100_000.0;
    let mut low = -5.0;
    let mut high = 0.0;
    for _ in 0..60 {
        let grid = (low + high) * 0.5;
        if plate_current(input_plate, grid) < input_required {
            low = grid;
        } else {
            high = grid;
        }
    }
    let required_grid = (low + high) * 0.5;
    let output_cathode = 150.0;
    let output_required = output_cathode / 48_500.0;
    let output_grid = output_cathode * 47_000.0 / 48_500.0;
    let report = format!(
        "DC consistency check; voltages relative to ground unless specified.\n\
         Input annotation: plate 80 V, resistor current {:.6} mA.\n\
         At zero grid bias the reduced tube law predicts {:.6} mA at 80 V.\n\
         Grid bias required by that law for the marked plate voltage: {:.6} V.\n\
         Corresponding current through the 1 MOhm grid return: {:.6} uA.\n\
         This is a sensitivity calculation, NOT an established grid-current model.\n\
         Output annotation: cathode 150 V, grid {:.6} V, Vgk {:.6} V, Vpk {:.6} V.\n\
         Required cathode current {:.6} mA; reduced-law plate current {:.9} mA.\n\
         Published Philips points for cross-check: 100 V/-1 V/0.5 mA and 250 V/-2 V/1.2 mA.\n\
         Model currents at those points: {:.6} mA and {:.6} mA.\n\
         Input bias is computed from published grid current; no coefficient was fitted to voltage annotations.\n",
        input_required * 1000.0,
        plate_current(input_plate, 0.0) * 1000.0,
        required_grid,
        -required_grid,
        output_grid,
        output_grid - output_cathode,
        SUPPLY_V - output_cathode,
        output_required * 1000.0,
        plate_current(SUPPLY_V - output_cathode, output_grid - output_cathode) * 1000.0,
        plate_current(100.0, -1.0) * 1000.0,
        plate_current(250.0, -2.0) * 1000.0,
    );
    print!("{report}");
    fs::write(directory.join("operating-point-check.txt"), report)?;
    let mut csv = BufWriter::new(File::create(directory.join("operating-points.csv"))?);
    writeln!(
        csv,
        "voltage_v,input_load_ma,input_zero_grid_ma,input_biased_ma,input_measured_bias_ma,output_load_ma,output_tube_ma"
    )?;
    for n in 0..=640 {
        let v = SUPPLY_V * n as f64 / 640.0;
        writeln!(
            csv,
            "{v},{},{},{},{},{},{}",
            (SUPPLY_V - v) / 100.0,
            plate_current(v, 0.0) * 1000.0,
            plate_current(v, required_grid) * 1000.0,
            plate_current(v, input_grid_bias()) * 1000.0,
            v / 48.5,
            plate_current(SUPPLY_V - v, -v * 1500.0 / 48_500.0) * 1000.0
        )?;
    }
    Ok(())
}

fn grid_bias_analysis(directory: &std::path::Path) -> std::io::Result<()> {
    let mut csv = BufWriter::new(File::create(directory.join("grid-current.csv"))?);
    writeln!(csv, "grid_v,current_ua,return_ua")?;
    for n in 0..=400 {
        let v = -1.0 + n as f64 / 200.0;
        writeln!(csv, "{v},{},{}", grid_current(v) * 1e6, -v)?;
    }
    let mut csv = BufWriter::new(File::create(directory.join("grid-bias.csv"))?);
    writeln!(
        csv,
        "time_s,source_peak_v,grid_min_v,grid_max_v,grid_mean_v"
    )?;
    let mut amps = Amplifiers::default();
    amps.set_rate(48_000.0);
    for ms in 0..500 {
        let amplitude = if (50..100).contains(&ms) { 4.0 } else { 0.0 };
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        let mut sum = 0.0;
        for n in 0..48 {
            amps.input_tick(amplitude * (TAU * n as f64 / 48.0).sin() / INPUT_FS_V);
            let v = amps.input_grid_voltage();
            low = low.min(v);
            high = high.max(v);
            sum += v;
        }
        writeln!(
            csv,
            "{},{amplitude},{low},{high},{}",
            ms as f64 / 1000.0,
            sum / 48.0
        )?;
    }
    Ok(())
}

fn input_model_analysis(directory: &std::path::Path) -> std::io::Result<()> {
    let mut summary = String::from("model,grid_dc_v,plate_dc_v,gain_vv\n");
    for model in 0..3 {
        let c = InputCircuit::for_model(model);
        summary.push_str(&format!("{model},{},{},{}\n", c.grid_q, c.plate_q, c.gain));
    }
    print!("{summary}");
    fs::write(directory.join("input-model-operating-points.csv"), summary)?;
    let mut csv = BufWriter::new(File::create(directory.join("input-model-transfer.csv"))?);
    writeln!(
        csv,
        "grid_ac_v,simple_plate_ac_v,grid_leak_plate_ac_v,full_plate_ac_v"
    )?;
    for n in 0..=600 {
        let x = n as f64 / 100.0 - 3.0;
        writeln!(
            csv,
            "{x},{},{},{}",
            InputCircuit::for_model(0).transfer(x),
            InputCircuit::for_model(1).transfer(x),
            InputCircuit::for_model(2).transfer(x)
        )?;
    }
    let mut csv = BufWriter::new(File::create(directory.join("input-model-wave.csv"))?);
    writeln!(csv, "time_ms,input_v,simple,grid_leak,full")?;
    let mut amps: [Amplifiers; 3] = std::array::from_fn(|i| {
        let mut a = Amplifiers::default();
        a.set_rate(192_000.0);
        a.select_input_model(i as i32);
        a
    });
    for n in 0..=100_608 {
        let x = (TAU * n as f64 / 192.0).sin();
        let y: [f64; 3] = std::array::from_fn(|i| amps[i].input_tick(x));
        if n >= 100_032 {
            writeln!(
                csv,
                "{},{x},{},{},{}",
                (n - 100_032) as f64 / 192.0,
                y[0],
                y[1],
                y[2]
            )?;
        }
    }
    Ok(())
}
