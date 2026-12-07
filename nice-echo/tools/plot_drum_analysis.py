#!/usr/bin/env python3
"""Plot CSV exported by the actual Rust models. Requires NumPy and ReportLab.

python plot_drum_analysis.py target/drum-analysis
No reference-site artwork or source text is used by this renderer.
"""
import sys
from pathlib import Path
import numpy as np
from reportlab.graphics.shapes import Drawing, String, Line, Rect
from reportlab.graphics.charts.lineplots import LinePlot
from reportlab.graphics.charts.barcharts import VerticalBarChart
from reportlab.graphics import renderPDF, renderSVG
from reportlab.lib.colors import HexColor, white

ROOT = Path(sys.argv[1] if len(sys.argv) > 1 else 'target/drum-analysis')
COLORS = [HexColor(c) for c in ['#17668b', '#d06b26', '#43823b', '#8856a7']]
TEXT = HexColor('#263445')

def label(d, x, y, text, size=10, anchor='start', color=TEXT):
    d.add(String(x, y, text, fontName='Helvetica', fontSize=size, textAnchor=anchor, fillColor=color))

def chart(d, x, y, w, h, series, names, title, xlim, ylim, xticks, yticks,
          xlabel, ylabel, xfmt=None, yfmt=None):
    p = LinePlot()
    p.x, p.y, p.width, p.height = x, y, w, h
    # LinePlot does not clip data to its axes. Keep sampled curves inside the
    # plotted bounds so long traces cannot overwrite neighbouring panels/text.
    p.data = [[(float(a), float(b)) for a, b in s
               if xlim[0] <= a <= xlim[1] and ylim[0] <= b <= ylim[1]] for s in series]
    p.joinedLines = 1
    for axis, limits, ticks in [(p.xValueAxis, xlim, xticks), (p.yValueAxis, ylim, yticks)]:
        axis.valueMin, axis.valueMax = limits
        axis.valueSteps = ticks
        axis.labels.fontName = 'Helvetica'
        axis.labels.fontSize = 9
        axis.strokeColor = HexColor('#9da8b5')
    p.yValueAxis.visibleGrid = True
    p.yValueAxis.gridStrokeColor = HexColor('#e3e8ee')
    p.yValueAxis.gridStrokeWidth = 0.5
    if xfmt: p.xValueAxis.labelTextFormat = xfmt
    if yfmt: p.yValueAxis.labelTextFormat = yfmt
    for i in range(len(series)):
        p.lines[i].strokeColor = COLORS[i]
        p.lines[i].strokeWidth = 1.7 if i == 0 else 1.3
    d.add(p)
    label(d, x, y+h+36, title, 14)
    lx = x
    for i, name in enumerate(names):
        d.add(Line(lx, y+h+18, lx+18, y+h+18, strokeColor=COLORS[i], strokeWidth=2))
        label(d, lx+23, y+h+14, name, 9)
        lx += max(130, len(name)*5.2+36)
    label(d, x+w/2, y-35, xlabel, 10, 'middle')
    label(d, x, y+h+2, ylabel, 9)


def canvas(title, subtitle):
    d = Drawing(1200, 880)
    d.add(Rect(0, 0, 1200, 880, fillColor=white, strokeColor=None))
    label(d, 35, 846, title, 22)
    label(d, 35, 824, subtitle, 11)
    return d


def save(d, name):
    renderPDF.drawToFile(d, str(ROOT / f'{name}.pdf'))
    renderSVG.drawToFile(d, str(ROOT / f'{name}.svg'))


def power_label(v):
    return f'{10.0**v:g}'


t = np.genfromtxt(ROOT/'transfer.csv', delimiter=',', names=True)
r = np.genfromtxt(ROOT/'response.csv', delimiter=',', names=True)
h = np.genfromtxt(ROOT/'distortion.csv', delimiter=',', names=True)
small_input_gain = float(10.0 ** (r['input_db'].max()/20))
small_output_gain = float(10.0 ** (r['output_db'].max()/20))
d = canvas('Nice Echo / Drum — amplifier simulation',
           'ECC83 model with measured grid-current law and dynamic input coupling. Predictions, not hardware measurements.')
# Linear references are shown only within the plotted voltage bounds.
a = np.linspace(-1.7, 1.0, 100)
b = np.linspace(-35, 100, 100)
chart(d, 85, 500, 455, 245,
      [list(zip(t['input_grid_v'],t['input_plate_ac_v'])), list(zip(a,-small_input_gain*a))],
      ['Load-line simulation','Small-signal tangent'], 'Input common-cathode stage',
      (-3,3),(-80,100),[-3,-2,-1,0,1,2,3],[-50,0,50,100], 'Grid signal (V peak)','Plate AC output (V)')
chart(d, 690, 500, 455, 245,
      [list(zip(t['output_grid_v'],t['output_cathode_ac_v'])), list(zip(b,small_output_gain*b))],
      ['Load-line simulation','Small-signal tangent'], 'Output cathode follower',
      (-100,100),(-45,115),[-100,-50,0,50,100],[-40,0,40,80], 'Grid AC signal (V peak)','Cathode AC output (V)')
chart(d, 85, 125, 455, 245,
      [list(zip(np.log10(r['frequency_hz']),r['input_db'])),list(zip(np.log10(r['frequency_hz']),r['output_db']))],
      ['Input (physical gain)','Output follower'], 'Small-signal frequency response',
      (np.log10(5),np.log10(20000)),(-30,40),[1,2,3,4],[-20,0,20,40], 'Frequency (Hz)','Gain (dB)',xfmt=power_label)
series=[]
for stage in [0,1]:
    rows=h[h['stage']==stage]
    series.append(list(zip(np.log10(rows['grid_vpk']),np.log10(np.maximum(rows['thd_percent'],1e-5)))))
chart(d, 690, 125, 455, 245,series,['Input stage','Output follower'], '1 kHz harmonic distortion (H2–H10)',
      (-3,2),(-5,2),[-3,-2,-1,0,1,2],[-4,-2,0,2], 'Stage grid signal (V peak)','THD (%)',xfmt=power_label,yfmt=power_label)
label(d,35,49,'Supply 160 V. Input plate load 100 kOhm, assumed AC load 500 kOhm; follower cathode 48.5 kOhm, AC load 47 kOhm.',10)
label(d,35,31,'Plate law fits a JJ nominal point; grid current uses the DAFx-2011 RSD-1 sample. Source annotations are not forced to match.',10)
save(d,'amplifiers')

wave=np.genfromtxt(ROOT/'oversampling.csv',delimiter=',',names=True)
n=len(wave); frequency=np.fft.rfftfreq(n,1/48000)
spectra=[]; rejection=[]
for name in ['off','x2','x4','x8']:
    spectrum=np.abs(np.fft.rfft(wave[name]))*2/n
    fundamental=spectrum[round(13500/48000*n)]
    alias=spectrum[round(7500/48000*n)]
    rejection.append(float(20*np.log10(fundamental/max(alias,1e-15))))
    spectra.append(list(zip(frequency[::2]/1000,np.maximum(20*np.log10(np.maximum(spectrum[::2],1e-15)),-140))))
d=canvas('Nice Echo / Drum — oversampling comparison',
         'Actual complete Drum DSP; 48 kHz host, 13.5 kHz sine at 0.9 peak, no selected delay heads. Magnetic saturation is absent.')
chart(d,85,425,1060,310,spectra,['Off (1x)','2x','4x','8x'], 'Output spectrum after warm-up',
      (0,24),(-140,0),[0,6,12,18,24],[-120,-90,-60,-30,0], 'Frequency (kHz)','Magnitude (dBFS)')
p=VerticalBarChart();p.x=105;p.y=125;p.width=650;p.height=190
p.data=[rejection];p.categoryAxis.categoryNames=['Off (1x)','2x','4x','8x']
p.valueAxis.valueMin=0;p.valueAxis.valueMax=max(100, np.ceil(max(rejection)/20)*20)
p.valueAxis.valueStep=20;p.valueAxis.labels.fontSize=10
p.bars[0].fillColor=COLORS[0];p.bars[0].strokeColor=COLORS[0]
d.add(p)
label(d,85,347,'Folded third harmonic at 7.5 kHz — suppression relative to the fundamental',14)
for i,value in enumerate(rejection): label(d,860,290-i*30,f'{["Off","2x","4x","8x"][i]}: {value:.1f} dB',13)
label(d,35,56,'The deliberately ultrasonic third harmonic folds to 7.5 kHz at 1x. This fixture measures alias suppression, not similarity to hardware.',10)
label(d,35,36,'All settings report 32 host samples of latency. Oversampling changes clear the old tail behind a short fade.',10)
save(d,'oversampling')
np.savetxt(ROOT/'alias-rejection.csv',np.array([[1,2,4,8],rejection]).T,delimiter=',',header='factor,third_harmonic_alias_rejection_dbc',comments='')
print('Third-harmonic alias rejection (dBc):',dict(zip(['1x','2x','4x','8x'],rejection)))

# DC check: independently drawn load lines, not reproduced schematic artwork.
bias = np.genfromtxt(ROOT/'operating-points.csv', delimiter=',', names=True)
d = canvas('Nice Echo / Drum — DC consistency check',
           'The drawn 160 V supply and resistor networks; annotation matching is not used to calibrate the plugin.')
x = bias['voltage_v']
chart(d,85,280,455,400,
      [list(zip(x,bias['input_load_ma'])),list(zip(x,bias['input_zero_grid_ma'])),list(zip(x,bias['input_measured_bias_ma']))],
      ['100k load','Old: grid = 0 V','New: grid = -0.359 V'], 'Input stage',
      (0,160),(0,4),[0,40,80,120,160],[0,1,2,3,4], 'Plate voltage (V)','Current (mA)')
chart(d,690,280,455,400,
      [list(zip(x,bias['output_load_ma'])),list(zip(x,bias['output_tube_ma']))],
      ['48.5k cathode return','Tube + DC grid divider'], 'Output follower',
      (0,160),(0,4),[0,40,80,120,160],[0,1,2,3,4], 'Cathode voltage (V)','Current (mA)')
label(d,85,200,'Input: measured grid-current law gives -0.359 V bias and a 67.8 V plate prediction.',12)
label(d,85,177,'The 47nF capacitor + 1M return now develop bias dynamically; no coefficient was fitted to the 80 V annotation.',11)
label(d,85,140,'Output: the marked 150 V would require 3.09 mA at Vpk = 10 V and Vgk = -4.64 V.',12)
label(d,85,117,'That point conflicts with ECC83 characteristics. The original scan repeats the annotation.',11)
label(d,85,70,'Intersections are model predictions, not measurements. Grid-current data represents one measured tube sample.',11)
save(d,'operating-points')


grid=np.genfromtxt(ROOT/'grid-current.csv',delimiter=',',names=True)
burst=np.genfromtxt(ROOT/'grid-bias.csv',delimiter=',',names=True)
d=canvas('Nice Echo / Drum — grid-leak bias and recovery',
         'Published RSD-1 grid-current characteristic + 47 nF coupling capacitor / 1 MOhm return, ideal source.')
chart(d,85,280,455,400,
      [list(zip(grid['grid_v'],grid['current_ua'])),list(zip(grid['grid_v'],grid['return_ua']))],
      ['Grid current','Return current (-Vg / 1M)'], 'Quiescent bias intersection',
      (-0.7,0),(0,3),[-0.6,-0.4,-0.2,0],[0,1,2,3], 'Grid voltage (V)','Current (microamp)')
chart(d,690,280,455,400,
      [list(zip(burst['time_s']*1000,burst['grid_mean_v']))],
      ['Cycle-mean grid voltage'], 'Recovery after overdrive',
      (0,300),(-4,0),[0,50,100,150,200,250,300],[-4,-3,-2,-1,0], 'Time (ms)','Grid DC bias (V)')
label(d,85,200,'4 V peak / 1 kHz burst from 50 to 100 ms. Each plotted point averages one complete period.',12)
label(d,85,175,'Positive-grid current charges the coupling capacitor, shifting the bias; it then recovers through the grid network.',11)
label(d,85,125,'The curve is independently implemented from Dempwolf & Zoelzer, DAFx-2011, equation 11 / table 1 (RSD-1).',11)
label(d,85,100,'It does not identify the valve fitted to an original Echorec. Plate law, source loading and parasitics remain approximations.',11)
save(d,'grid-bias')


models=np.genfromtxt(ROOT/'input-model-transfer.csv',delimiter=',',names=True)
wave=np.genfromtxt(ROOT/'input-model-wave.csv',delimiter=',',names=True)
d=canvas('Nice Echo / Drum — input tube models',
         'Simple vs Grid-leak vs Full: independent production implementations. Source 1 V peak / 1 kHz, nominal gain matched.')
chart(d,85,280,455,400,
      [list(zip(models['grid_ac_v'],models[name])) for name in ['simple_plate_ac_v','grid_leak_plate_ac_v','full_plate_ac_v']],
      ['Simple','Grid-leak','Full'], 'Static plate transfer about each bias',
      (-2,2),(-85,120),[-2,-1,0,1,2],[-80,-40,0,40,80,120], 'Grid excursion from bias (V)','Plate AC output (V)')
chart(d,690,280,455,400,
      [list(zip(wave['time_ms'],wave[name])) for name in ['simple','grid_leak','full']],
      ['Simple','Grid-leak','Full'], 'Steady-state dynamic input stage',
      (0,3),(-1.5,1.5),[0,1,2,3],[-1.5,-1,-0.5,0,0.5,1,1.5], 'Time (ms)','Normalized output')
label(d,85,200,'Simple: original zero-grid-bias law; Grid-leak: that law + measured grid current and dynamic capacitor charging.',11)
label(d,85,175,'Full: measured RSD-1 plate/grid characteristic pair + dynamic capacitor charging. Output and record stages are unchanged.',11)
label(d,85,125,'Predicted input plate DC: Simple 46.1 V, Grid-leak 67.8 V, Full 76.8 V. No fit to the schematic voltage annotation.',11)
label(d,85,100,'Full still omits valve parasitics and source impedance; this is not a full original-unit circuit simulation.',11)
save(d,'input-models')
