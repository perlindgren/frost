"""Independent complex-frequency nodal reference for the documented nominal model.
No Rust model code is used. Run with Python 3 to regenerate ac.csv.
The bilinear frequency matches trapezoidal capacitor companions at 384 kHz.
"""
import cmath
import csv
from pathlib import Path
RATE = 384000

def solve(a, b):
    for k in range(len(b)):
        pivot = max(range(k, len(b)), key=lambda r: abs(a[r][k]))
        a[k], a[pivot] = a[pivot], a[k]
        b[k], b[pivot] = b[pivot], b[k]
        d = a[k][k]
        a[k] = [x / d for x in a[k]]
        b[k] /= d
        for r in range(len(b)):
            if r == k:
                continue
            d = a[r][k]
            a[r] = [x - d*y for x, y in zip(a[r], a[k])]
            b[r] -= d*b[k]
    return b

def network(size, edges, sources, constraint=None):
    a = [[0j]*size for _ in range(size)]
    b = [0j]*size
    for p,q,g in edges:
        for i,j in [(p,q), (q,p)]:
            if i < 0:
                continue
            a[i][i] += g
            if j >= 0:
                a[i][j] -= g
    for node, g in sources:
        a[node][node] += g
        b[node] += g
    if constraint:
        a[-1] = constraint
        b[-1] = 0
    return solve(a,b)

def response(f, drive, tone, level, model, pad=0):
    od1 = model == 3
    sd1 = model in (2,3)
    z = cmath.exp(-2j*cmath.pi*f/RATE)
    s = 2*RATE*(1-z)/(1+z)
    if model == 7:
        # Independent complex small-signal Muff, parts as stamped by the Rust
        # model: four published-gain inverters, the 470p lag and the 1uF
        # series capacitor as trapezoidal companions, and the junctions at
        # zero bias carrying the house nominal conductance 2*IS/NVT.
        gd = 2*2.52e-9/.045
        hp = lambda c, rs, rl: s*c*rl / (1+s*c*(rs+rl))
        gain = hp(1e-6, 39000, 20400)
        gain *= -9.6/(1+s*470000*470e-12)
        gain *= hp(100e-9, 9000, 101000)
        bottom = max(1000.0, 100000*drive)
        top = max(.1, 100000*(1-drive))
        r1 = top*bottom/(top+bottom) + 1000 + 10000
        def stage(amp, r):
            edges = [(0,-1,1/100000),(0,2,1/470000+s*470e-12),
                     (0,1,gd),(1,2,s*1e-6)]
            return network(3,edges,[(0,1/r)],[amp,0,1])[2]
        gain *= (bottom/(top+bottom))*stage(26,r1)
        gain *= hp(100e-9, 9800, 110000)
        gain *= stage(30,19800)
        # Treble path: 4n into the pot top, 22k holding the node down. Bass
        # path: 39k into the pot bottom, 10n shunting it. The pot pans; the
        # 14.5k ahead of it is the clipping stage's collector.
        edges = [(0,1,s*4e-9),(0,2,1/39000),(1,-1,1/22000),(2,-1,s*10e-9),
                 (1,3,1/max(.1,100000*(1-tone))),(3,2,1/max(.1,100000*tone)),
                 (3,-1,1/1e6)]
        gain *= -4.5*network(4,edges,[(0,1/14500)])[3]
        low = max(.1,100000*level)
        to_load = 1/(1/low+1/1e6)
        return gain*to_load/(max(.1,100000*(1-level))+to_load)
    if model == 6:
        # Independent small-signal Fuzz Face: the published germanium table's
        # two transistors solve their shared bias by this reference's own
        # Newton pass with a numeric Jacobian, and the linearised pair is
        # stamped with the bypassed emitter pot, the split collector load and
        # the output capacitor into the volume pot exactly as the parts sit.
        vt, ar = .02585, 20.0
        devs = [(85.8e-9, 85.0), (120.8e-9, 120.0)]
        def f(sat, v):
            return sat * (cmath.exp(v / vt) - 1.0)
        def currents(k, vbe, vbc):
            sat, beta = devs[k]
            back = sat / ar
            return (f(sat / beta, vbe) + f(back, vbc),
                    f(sat, vbe) - f(sat + back, vbc))
        def residual(u):
            b, n, e, c = u
            ib1, ic1 = currents(0, b, b - n)
            ib2, ic2 = currents(1, n - e, n - c)
            tap = (c / 8200.0 + 9.0 / 470.0) / (1 / 8200.0 + 1 / 470.0)
            return [ib1 + (b - e) / 1e5,
                    (n - 9.0) / 33000.0 + ic1 + ib2,
                    -(ib2 + ic2) + e / 1000.0 + (e - b) / 1e5,
                    ic2 + (c - tap) / 8200.0]
        u = [0.2, 0.7, 0.5, 4.5]
        norm = lambda v: max(abs(x) for x in v)
        for _ in range(200):
            r = residual(u)
            jac = [[0.0] * 4 for _ in range(4)]
            for k in range(4):
                step = 1e-7 * max(1.0, abs(u[k]))
                u[k] += step
                up = residual(u)
                u[k] -= 2 * step
                dn = residual(u)
                u[k] += step
                for i in range(4):
                    jac[i][k] = (up[i] - dn[i]) / (2 * step)
            d = solve([[x for x in row] for row in jac], [-x for x in r])
            m = norm(d)
            if m > 0.25:
                d = [x * 0.25 / m for x in d]
            # Back off whenever a trial step grows the residual, the same
            # discipline a damped Newton keeps in the live model.
            trial = [x + y for x, y in zip(u, d)]
            base, best = norm(r), norm(residual(trial))
            for _ in range(12):
                if best <= base:
                    break
                d = [x * 0.5 for x in d]
                trial = [x + y for x, y in zip(u, d)]
                best = norm(residual(trial))
            u = [float(x.real) for x in trial]
            if norm(residual(u)) < 1e-15:
                break
        b, n, e, c = u
        slopes = []
        for k, (sat, beta) in enumerate(devs):
            vbe, vbc = (b, b - n) if k == 0 else (n - e, n - c)
            gm = sat / vt * cmath.exp(vbe / vt)
            # The reverse junction's own slope, at its own exponential: the
            # collector current answers the collector-base voltage with the
            # (1 + 1/AR)-scaled reverse gradient, not the forward one.
            gr = sat / ar / vt * cmath.exp(vbc / vt)
            slopes.append((gm / beta, gr, gm, -gr * (ar + 1.0)))
        # Nodes: base, shared, emitter, collector, pot wiper, tap, pot top,
        # jack. The rail is AC ground.
        # The plugin's tone knob is the output capacitor itself, from the
        # stock 10n to the celebrated 100n, the same law the module declares.
        c3 = 10e-9 + tone * (100e-9 - 10e-9)
        edges = [(0, 2, 1e-5), (1, -1, 1 / 33000.0), (3, 5, 1 / 8200.0),
                 (5, -1, 1 / 470.0), (5, 6, s * c3),
                 (6, 7, 1 / max(.1, 5e5 * (1 - level))),
                 (7, -1, 1 / max(.1, 5e5 * level)), (7, -1, 1 / 1e6),
                 (2, 4, 1 / max(.1, 1e3 * (1 - drive))),
                 (4, -1, 1 / max(.1, 1e3 * drive)), (4, -1, s * 20e-6)]
        a = [[0j] * 8 for _ in range(8)]
        rhs = [0j] * 8
        for p, q, g in edges:
            for i, j in [(p, q), (q, p)]:
                if i < 0:
                    continue
                a[i][i] += g
                if j >= 0:
                    a[i][j] -= g
        # The declared pad: an 8k2 series, 1k shunt L-pad in front of C1,
        # which stands as a Thevenin source k behind an impedance zo. The
        # trapezoidal capacitor in series with a resistance folds to one
        # companion of its own — the same algebra the Rust model folds.
        if pad:
            k = 1000.0 / 9200.0
            zo = 8200.0 * 1000.0 / 9200.0
            y = s * 2.2e-6 / (1.0 + zo * s * 2.2e-6)
            a[0][0] += y
            rhs[0] += y * k
        else:
            a[0][0] += s * 2.2e-6
            rhs[0] += s * 2.2e-6
        for k, (be, bc, ce, cr) in enumerate(slopes):
            if k == 0:
                base, coll, emit = 0, 1, None
            else:
                base, coll, emit = 1, 3, 2
            # The base and collector currents leave their nodes and arrive
            # at the emitter, each a weighted difference of two node voltages.
            outflows = [(base, [(be, base, emit), (bc, base, coll)]),
                        (coll, [(ce, base, emit), (cr, base, coll)])]
            for node, own in outflows:
                for g, p, q in own:
                    a[node][p] += g
                    if q is not None:
                        a[node][q] -= g
                    if emit is not None:
                        a[emit][p] -= g
                        if q is not None:
                            a[emit][q] += g
        return solve(a, rhs)[7]
    if model == 8:
        # Independent complex small-signal Fuzz-Tone: the three declared
        # germanium junctions solve the box's leakage-set bias by this
        # reference's own Newton pass with a numeric Jacobian — and the
        # cell's rest droop with it, three passes of the same fixed point,
        # because the declared internal resistance sags the rail by what
        # the resting box draws. The linearised devices are then stamped
        # with the megohm bleed and the 100k-and-10n input behind it, the
        # bridged base chain and its 470k, the two 1uF links, the 56k and
        # volume pot behind the 10n, and the 1n cable into the megohm
        # load; the tone knob is absent, as the production box had none.
        vt = 0.02585
        rail0 = 1.5
        pot = max(0.1, 50000 * drive)
        chain = 2200.0 + 22000.0 * pot / (22000.0 + pot)
        devs = [(2.0e-6, 85.0, 0.7e-6), (0.8e-6, 120.0, 0.5e-6), (2.0e-6, 85.0, 6.0e-6)]
        def currents(k, vbe, vbc):
            sat, beta, back = devs[k]
            return (sat / beta * (cmath.exp(vbe / vt) - 1.0) + back * (cmath.exp(vbc / vt) - 1.0),
                    sat * (cmath.exp(vbe / vt) - cmath.exp(vbc / vt)) - back * (cmath.exp(vbc / vt) - 1.0))
        def residual(u, rail):
            b1, e1, b2, c2, b3, c3 = u
            ib1, ic1 = currents(0, b1 - e1, b1 - rail)
            ib2, ic2 = currents(1, b2, b2 - c2)
            ib3, ic3 = currents(2, b3, b3 - c3)
            return [ib1 + b1 / 1e6,
                    -(ib1 + ic1) + e1 / 10000.0,
                    b2 / chain + (b2 - rail) / 470000.0 + ib2,
                    ic2 + (c2 - rail) / 10000.0,
                    b3 / 10000.0 + ib3,
                    ic3 + (c3 - rail) / 10000.0]
        norm = lambda v: max(abs(x) for x in v)
        u = [0.5, 0.3, 0.05, 1.4, 0.015, 1.45]
        sag = 0.0
        for _ in range(3):
            rail = rail0 - sag
            for _ in range(200):
                r = residual(u, rail)
                jac = [[0.0] * 6 for _ in range(6)]
                for k in range(6):
                    step = 1e-7 * max(1.0, abs(u[k]))
                    u[k] += step
                    up = residual(u, rail)
                    u[k] -= 2 * step
                    dn = residual(u, rail)
                    u[k] += step
                    for i in range(6):
                        jac[i][k] = (up[i] - dn[i]) / (2 * step)
                d = solve([[x for x in row] for row in jac], [-x for x in r])
                m = norm(d)
                if m > 0.25:
                    d = [x * 0.25 / m for x in d]
                trial = [x + y for x, y in zip(u, d)]
                base, best = norm(r), norm(residual(trial, rail))
                for _ in range(12):
                    if best <= base:
                        break
                    d = [x * 0.5 for x in d]
                    trial = [x + y for x, y in zip(u, d)]
                    best = norm(residual(trial, rail))
                u = [float(x.real) for x in trial]
                if norm(residual(u, rail)) < 1e-16:
                    break
            b1, e1, b2, c2, b3, c3 = u
            ib1, ic1 = currents(0, b1 - e1, b1 - rail)
            sag = (ic1 + (rail - c2) / 10000.0 + (rail - c3) / 10000.0
                   + (rail - b2) / 470000.0) * 100.0
        rail = rail0 - sag
        # Nine nodes: the six device nodes, the plate, the wiper, and the
        # rail itself. The declared cell sag makes the rail a live node:
        # it moves by minus the declared resistance times what the box
        # draws — Q1's collector and the three resistive loads that hang
        # off the rail — relaxed at the declared one pole, and this row
        # spells that relaxation the way the model performs it, explicitly
        # once per sample, in z at the sample rate rather than bilineared.
        # The loop is real physics of a single AA, so this reference
        # stamps it too.
        a = [[0j] * 9 for _ in range(9)]
        rhs = [0j] * 9
        for p, q, g in [(0, -1, 1e-6), (1, -1, 1e-4), (2, -1, 1 / chain),
                        (2, 8, 1 / 470000.0), (1, 2, s * 1e-6),
                        (3, 8, 1e-4), (3, 4, s * 1e-6), (4, -1, 1e-4),
                        (5, 8, 1e-4), (5, 6, s * 10e-9), (6, -1, 1 / 56000.0),
                        (6, 7, 1 / max(0.1, 500000 * (1 - level))),
                        (7, -1, 1 / max(0.1, 500000 * level))]:
            for i, j in [(p, q), (q, p)]:
                if i < 0:
                    continue
                a[i][i] += g
                if j >= 0:
                    a[i][j] -= g
        # The cable: a 1n series capacitor into the megohm load, one
        # companion branch at the wiper. The input: the pad's Thevenin
        # source and impedance, both behind the 100k, folded through the
        # 10n exactly as the module folds them.
        y = s * 1e-9 / (1 + s * 1e-9 * 1e6)
        a[7][7] += y
        zin = 100000.0 + (8200.0 * 1000.0 / 9200.0 if pad else 0.0)
        k = 1000.0 / 9200.0 if pad else 1.0
        y = s * 10e-9 / (1 + zin * s * 10e-9)
        a[0][0] += y
        rhs[0] += y * k
        for k, (sat, beta, back) in enumerate(devs):
            vbe, vbc = ((b1 - e1, b1 - rail) if k == 0 else
                        (b2, b2 - c2) if k == 1 else (b3, b3 - c3))
            gm = sat / vt * cmath.exp(vbe / vt)
            gb, gc = gm / beta, gm
            gr = back / vt * cmath.exp(vbc / vt)
            grc = -gr * (1.0 + back / sat)
            # Base and collector currents leave their nodes into the
            # transistor; the emitter returns their sum. A terminal tied
            # to the rail or to ground is AC ground: its current still
            # moves its sibling terminals' stamps, but owns no row.
            if k == 0:
                a[0][0] += gb + gr
                a[0][1] -= gb
                a[1][0] -= gb + gr + gc + grc
                a[1][1] += gb + gc
            else:
                base, coll = (2, 3) if k == 1 else (4, 5)
                a[base][base] += gb + gr
                a[base][coll] -= gr
                a[coll][base] += gc + grc
                a[coll][coll] -= grc
            if k == 0:
                gm1, grc1 = gm, grc
        g_rail = 1 / 470000.0 + 1e-4 + 1e-4
        a[8][8] += (z - 1.0) * RATE * 0.15 + 1.0 + 100.0 * g_rail
        a[8][0] -= 100.0 * (gm1 + grc1)
        a[8][1] += 100.0 * gm1
        a[8][2] += 100.0 / 470000.0
        a[8][3] += 100.0 * 1e-4
        a[8][5] += 100.0 * 1e-4
        v = solve(a, rhs)
        # The load sits on the far side of the 1n cable: the wiper's
        # voltage reaches the megohm through a high-pass of its own.
        return v[7] * s * 1e-9 * 1e6 / (1 + s * 1e-9 * 1e6)
    if model == 4:
        # Independent complex small-signal RAT, including backward-Euler op-amp pole.
        gain = network(2, [(0,-1,1/1e6),(0,1,1/1000),(1,-1,s*1e-9)], [(0,s*22e-9)])[1]
        zf = 1/(1/max(.1,100000*drive**2)+s*100e-12)
        yg = 1/(47+1/(s*2.2e-6))+1/(560+1/(s*4.7e-6))
        a = (2*cmath.pi*1e6)/(RATE*(1-z)+2*cmath.pi*1e6/100000)
        gain *= a*(1+zf*yg)/(a+1+zf*yg)
        edges = [(0,1,1/1000),(1,-1,2*2.52e-9/.045),
                 (1,2,1/(1500+100000*tone**2)),(2,-1,s*3.3e-9),
                 (2,3,s*22e-9),(3,-1,1/1e6)]
        gain *= network(4,edges,[(0,s*4.7e-6)])[3]
        edges = [(0,1,1/max(.1,100000*(1-level**2))),
                 (1,-1,1/max(.1,100000*level**2)+1/1e6)]
        return gain * network(2,edges,[(0,s*1e-6)])[1]
    hp = lambda c, rs, rl: s*c*rl / (1+s*c*(rs+rl))
    gain = hp(47e-9 if sd1 else 22e-9,1000 if od1 else (10000 if sd1 else 1000),470000 if sd1 else 510000)
    gain *= hp(4.7e-9 if od1 else (18e-9 if sd1 else 1e-6),0,100000 if sd1 else 10000)
    resistance = 33000+1000000*drive if sd1 else 51000+500000*drive**2
    diode_g = (1.5 if sd1 else 2)*2.52e-9/.045
    zf = 1/(1/resistance+(0 if sd1 else s*51e-12)+diode_g)
    gain *= 1+zf/(4700+1/(s*47e-9))
    gleft = 1/max(.1,20000*tone)
    gright = 1/max(.1,20000*(1-tone))
    cpositive, cwiper = (18e-9,27e-9) if sd1 else (220e-9,220e-9)
    edges = [(0,-1,s*cpositive),(0,1,gleft),(1,3,gright),(1,2,s*cwiper),(2,-1,1/(470 if sd1 else 220)),(3,4,1/(10000 if sd1 else 1000)+(s*10e-9 if sd1 else 0))]
    if not sd1:
        edges.append((0,-1,1/10000))
    nodes = network(5,edges,[(0,1/(10000 if sd1 else 1000))],[-1,0,0,1,0])
    gain *= -1/(1+s*10000*18e-9) if od1 else nodes[4]
    pos = level if sd1 else level**2
    pot = 10000 if sd1 else 100000
    edges = [(0,1,1/(4700 if sd1 else 1000)),(1,2,1/max(.1,pot*(1-pos))),(2,-1,1/max(.1,pot*pos)),(2,3,1/(22000 if sd1 and not od1 else .1)),(3,4,s*(47e-9 if sd1 else 100e-9)),(4,-1,1/(1000000 if sd1 else 510000))]
    if sd1 and not od1:
        edges.append((3,-1,1/22000))
    nodes = network(5,edges,[(0,s*1e-6)])
    gain *= nodes[4]
    shunt = 10000 if model == 0 else 100000
    series = [100,470,1000,1000][model]
    load = 1/(1/shunt+1/1000000)
    return gain*hp(1e-6 if sd1 else 10e-6,series,load)

with Path(__file__).with_name('ac.csv').open('w', newline='') as file:
    w = csv.writer(file, lineterminator='\n')
    w.writerow(['frequency','drive','tone','level','model','real','imag'])
    for model in [0,1,2,3,4,6,7]:
        for drive,tone in [(0,.2),(.5,.5),(1,.8)]:
            for f in [375,1500,6000]:
                h = response(f,drive,tone,.7,model)
                w.writerow([f,drive,tone,.7,model,h.real,h.imag])
    # The pad rows, appended so every row written before the selector
    # existed keeps its exact bytes: the same nine Face settings through
    # the 8k2/1k divider, spelled by the eighth field.
    for drive,tone in [(0,.2),(.5,.5),(1,.8)]:
        for f in [375,1500,6000]:
            h = response(f,drive,tone,.7,6,1)
            w.writerow([f,drive,tone,.7,6,h.real,h.imag,1])
    # The Fizz Tune rows join the same way, and so do its pad rows: the
    # follower's megohm lets the divider act nearly whole, where the
    # sibling box's low input made it mostly a load.
    for drive,tone in [(0,.2),(.5,.5),(1,.8)]:
        for f in [375,1500,6000]:
            h = response(f,drive,tone,.7,8)
            w.writerow([f,drive,tone,.7,8,h.real,h.imag])
    for drive,tone in [(0,.2),(.5,.5),(1,.8)]:
        for f in [375,1500,6000]:
            h = response(f,drive,tone,.7,8,1)
            w.writerow([f,drive,tone,.7,8,h.real,h.imag,1])
    # The Fuzz-Tone's panel as a player actually sets it: FUZZ and VOLUME
    # both maxed, the tone knob absent as ever. The reference stamps what
    # that panel can offer jack-to-out, and docs/fuzz-faces.md explains
    # why the published rest point itself bounds the answer near 16 dB.
    for f in [375,1500,6000]:
        h = response(f,1.0,1.0,1.0,8)
        w.writerow([f,1.0,1.0,1.0,8,h.real,h.imag])
