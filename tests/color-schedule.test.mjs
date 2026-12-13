import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const project = new URL('../', import.meta.url);

function loadEngine(overrides = {}) {
  const source = readFileSync(new URL('src/main.js', project), 'utf8')
    .replace(/^import\s+[^;]+;\s*$/gm, '')
    .replace(/const boot = \(async function boot\(\) \{[\s\S]*?\}\)\(\);/, '');

  const storage = new Map(Object.entries(overrides.storage || {}));
  const elements = new Map(Object.entries(overrides.elements || {}));
  const listeners = new Map();

  const makeEl = (id) => {
    if (!elements.has(id)) {
      elements.set(id, {
        id,
        value: '',
        checked: false,
        textContent: '',
        innerHTML: '',
        style: { setProperty() {} },
        classList: {
          _set: new Set(),
          add(c) { this._set.add(c); },
          remove(c) { this._set.delete(c); },
          toggle(c, f) { if (f === undefined) { this._set.has(c) ? this._set.delete(c) : this._set.add(c); } else if (f) this._set.add(c); else this._set.delete(c); },
          contains(c) { return this._set.has(c); },
        },
        attrs: new Map(),
        setAttribute(k, v) { this.attrs.set(k, String(v)); },
        getAttribute(k) { return this.attrs.get(k) ?? null; },
        addEventListener(evt, fn) {
          const key = `${id}:${evt}`;
          if (!listeners.has(key)) listeners.set(key, []);
          listeners.get(key).push(fn);
        },
        querySelectorAll() { return []; },
      });
    }
    return elements.get(id);
  };

  const context = vm.createContext({
    console,
    Math,
    Date,
    Intl,
    Number,
    String,
    Boolean,
    Array,
    Object,
    JSON,
    Promise,
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: overrides.setInterval || (() => 1),
    clearInterval: overrides.clearInterval || (() => {}),
    ...(overrides.globals || {}),
    window: { addEventListener() {}, ...(overrides.window || {}) },
    document: {
      documentElement: {
        style: { setProperty() {} },
        setAttribute() {},
        removeAttribute() {},
      },
      activeElement: null,
      querySelector: sel => (sel.startsWith('#') ? makeEl(sel.slice(1)) : null),
      addEventListener() {},
    },
    localStorage: {
      getItem: k => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, v),
    },
    invoke: overrides.invoke || (async () => ({ applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] })),
    getVersion: async () => '1.1.0',
    checkUpdate: async () => null,
    relaunch: async () => {},
    _storage: storage,
    _elements: elements,
    _listeners: listeners,
  });

  vm.runInContext(source, context);
  return context;
}

test('kelvinToRgb: 6500K is exact neutral white and warmth reduces blue & green monotonically', () => {
  const ctx = loadEngine();
  const d65 = ctx.kelvinToRgb(6500);
  assert.deepEqual({ ...d65 }, { r: 1, g: 1, b: 1 });

  const k4200 = ctx.kelvinToRgb(4200);
  const k3400 = ctx.kelvinToRgb(3400);
  const k2300 = ctx.kelvinToRgb(2300);
  const k1800 = ctx.kelvinToRgb(1800);

  assert.equal(k3400.r, 1);
  assert.ok(k4200.g > k3400.g && k3400.g > k2300.g && k2300.g > k1800.g);
  assert.ok(k4200.b > k3400.b && k3400.b > k2300.b);
  assert.equal(k1800.b, 0);
});

test('buildGammaRamp: constructs 256-entry 16-bit LUT for normal and darkroom modes', () => {
  const ctx = loadEngine();
  const neutral = ctx.buildGammaRamp(6500, 100, 'normal');
  assert.equal(neutral.r.length, 256);
  assert.equal(neutral.r[0], 0);
  assert.equal(neutral.r[255], 65535);
  assert.equal(neutral.g[255], 65535);
  assert.equal(neutral.b[255], 65535);

  const darkroom = ctx.buildGammaRamp(3400, 100, 'darkroom');
  assert.equal(darkroom.r[255], 65535);
  assert.equal(darkroom.g[255], 0);
  assert.equal(darkroom.b[255], 0);
});

test('curveAt holds each warmth, then fades into the next point along its shape', () => {
  const ctx = loadEngine();
  const pts = ctx.normalizePoints([
    { t: 1200, k: 3500, fade: 60, ease: 'linear' },
    { t: 420, k: 6500, fade: 30, ease: 'linear' },
  ]);
  assert.deepEqual([...pts.map(p => p.t)], [420, 1200]);
  assert.equal(ctx.curveAt(1000, pts).kelvin, 6500);
  assert.equal(ctx.curveAt(1140, pts).kelvin, 6500);
  assert.equal(ctx.curveAt(1170, pts).kelvin, 5000);
  assert.equal(ctx.curveAt(1170, pts).fading, true);
  assert.equal(ctx.curveAt(1200, pts).kelvin, 3500);
  assert.equal(ctx.curveAt(300, pts).kelvin, 3500, 'holds across midnight');
  assert.equal(ctx.curveAt(405, pts).kelvin, 5000);

  // Shapes: slow start is behind a straight line halfway, fast start ahead.
  const shaped = ease => ctx.curveAt(1170, ctx.normalizePoints([pts[0], { ...pts[1], ease }])).kelvin;
  assert.ok(shaped('easeIn') > 5000);
  assert.ok(shaped('easeOut') < 5000);
  assert.equal(shaped('smooth'), 5000);

  // Fade 0 is an instant step.
  const step = ctx.normalizePoints([{ t: 420, k: 6500, fade: 0 }, { t: 1200, k: 3500, fade: 0 }]);
  assert.equal(ctx.curveAt(1199, step).kelvin, 6500);
  assert.equal(ctx.curveAt(1200, step).kelvin, 3500);
});

test('the 1.3.0 sunset settings become a curve with the same warmths', () => {
  const ctx = loadEngine({ storage: { 'nightlight.dayK': '6000', 'nightlight.sunsetK': '3000', 'nightlight.nightK': '1900', 'nightlight.wakeTime': '8', 'nightlight.mode': '"solar"' } });
  const pts = vmGet(ctx, 'state.points');
  assert.deepEqual(pts.map(p => [p.t, p.k]), [[0, 1900], [480, 6000], [1170, 3000]]);
  assert.equal(vmGet(ctx, 'state.mode'), 'schedule');
});

test('adding a point keeps the curve the same until it is dragged; delete keeps at least one', () => {
  const ctx = loadEngine();
  const before = [0, 300, 700, 1000, 1200, 1400].map(m => ctx.curveAt(m).kelvin);
  ctx.addPointAt(1000);
  assert.equal(vmGet(ctx, 'state.points.length'), 4);
  assert.equal(vmGet(ctx, 'state.points[state.selectedPoint].t'), 1000);
  assert.deepEqual([0, 300, 700, 1000, 1200, 1400].map(m => ctx.curveAt(m).kelvin), before);
  assert.match(ctx._storage.get('nightlight.points'), /"t":1000/);

  ctx.moveSelectedPoint(1010, 2000);
  ctx.curveEdited();
  assert.equal(ctx.curveAt(1010).kelvin, 2000);

  for (let i = 0; i < 6; i++) ctx.deleteSelectedPoint();
  assert.equal(vmGet(ctx, 'state.points.length'), 1);
  assert.equal(ctx.curveAt(123).kelvin, vmGet(ctx, 'state.points[0].k'));
});

test('a point cannot be moved onto another point, and the fade handle clamps to the gap', () => {
  const ctx = loadEngine();
  vm.runInContext('state.selectedPoint = 1;', ctx); // 19:30
  assert.equal(ctx.moveSelectedPoint(420), false);
  assert.equal(ctx.moveSelectedPoint(1180), true);
  ctx.setSelectedFadeStart(1100);
  assert.equal(vmGet(ctx, 'state.points[1].fade'), 80);
  ctx.setSelectedFadeStart(1185); // dragged just past the point: no fade
  assert.equal(vmGet(ctx, 'state.points[1].fade'), 0);
  ctx.setSelectedFadeStart(100); // before the previous point: the whole gap
  assert.equal(vmGet(ctx, 'state.points[1].fade'), 720, 'capped at 12 hours');
});

test('presets keep your times and only swap the warmths', () => {
  const ctx = loadEngine();
  ctx.selectPreset('coding', false);
  assert.deepEqual(vmGet(ctx, 'state.points').map(p => [p.t, p.k]), [[420, 6000], [1170, 3000], [1380, 1900]]);
});

test('pause until morning ends when the curve next reaches its daytime warmth', () => {
  const ctx = loadEngine();
  const evening = new Date(2026, 11, 12, 22, 0);
  const t = ctx.nextMorning(evening);
  assert.equal(t.getDate(), 13);
  assert.equal(t.getHours() * 60 + t.getMinutes(), 420);
});

test('resetSettings syncs keepOnClose=false to native backend and clears movie/pause timers', async () => {
  const calls = [];
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    storage: { 'nightlight.keepOnClose': 'true', 'nightlight.pauseUntil': String(Date.now() + 60000), 'nightlight.pauseMode': '"1h"' },
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
    },
  });

  ctx.resetSettings();
  await Promise.resolve();
  const keepCall = calls.find(c => c.cmd === 'set_keep_gamma_on_exit');
  assert.ok(keepCall);
  assert.equal(keepCall.args.keep, false);
  assert.equal(ctx._storage.get('nightlight.pauseUntil'), '0');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), 'null');
});

test('sliders and stepKelvin persist pause cancellation and manualK', () => {
  const ctx = loadEngine({
    storage: {
      'nightlight.mode': '"manual"',
      'nightlight.pauseUntil': String(Date.now() + 60000),
      'nightlight.pauseMode': '"1h"',
    },
  });
  ctx.bindEvents();
  const listeners = ctx._listeners.get('slider-manual:input');
  assert.ok(listeners && listeners.length > 0);
  listeners[0]({ target: { value: '2700' } });

  assert.equal(ctx._storage.get('nightlight.manualK'), '2700');
  assert.equal(ctx._storage.get('nightlight.pauseUntil'), '0');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), 'null');
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');

  // Re-pause and confirm stepKelvin also persists pause cancellation
  ctx.pauseForOneHour();
  ctx.stepKelvin(-1);
  assert.equal(ctx._storage.get('nightlight.manualK'), '2500');
  assert.equal(ctx._storage.get('nightlight.pauseUntil'), '0');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), 'null');
});

test('pushGammaToHardware sends monotonic seq, retries after failure, and displays clamped hardware multipliers', async () => {
  const calls = [];
  let failNext = true;
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === 'apply_display_gamma') {
        if (failNext) {
          failNext = false;
          throw new Error('transient GDI error');
        }
        return {
          applied: true,
          stale: false,
          displaysTotal: 1,
          displaysUpdated: 1,
          strength: 0.65,
          multipliers: [1.0, 0.72, 0.55],
          requested: [1.0, 0.2, 0.0],
        };
      }
      return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
    },
  });

  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  assert.equal(calls.length, 1);
  const firstSeq = calls[0].args.seq;
  assert.ok(Number.isSafeInteger(firstSeq));

  // Same key MUST retry because the first attempt failed
  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  assert.equal(calls.length, 2);
  assert.equal(calls[1].args.seq, firstSeq + 1);
  assert.match(ctx._elements.get('driver-status').textContent, /GDI Range Limited · 65%/);
  assert.equal(ctx._elements.get('channel-rgb').textContent, 'R 1.000 · G 0.720 · B 0.550');
});

test('Movie Mode expires automatically after movieUntil passes', () => {
  const ctx = loadEngine({
    storage: {
      'nightlight.effect': '"movie"',
      'nightlight.movieUntil': String(Date.now() - 1000),
    },
  });
  const out = ctx.evaluateCurrentOutput(new Date());
  assert.notEqual(out.phase, 'Movie Mode');
  assert.equal(ctx._storage.get('nightlight.effect'), '"normal"');
  assert.equal(ctx._storage.get('nightlight.movieUntil'), '0');
});

test('a reloaded page starts its gamma seq above the previous page load, so the native side does not drop it as stale', async () => {
  const seqs = [];
  const invoke = async (cmd, args) => {
    if (args && 'seq' in args) seqs.push(args.seq);
    return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
  };
  const first = loadEngine({ window: { __TAURI_INTERNALS__: {} }, invoke });
  for (const k of [3000, 2900, 2800]) await first.pushGammaToHardware(k, 100, 'normal', false);
  await new Promise(r => setTimeout(r, 2));
  const reloaded = loadEngine({ window: { __TAURI_INTERNALS__: {} }, invoke });
  await reloaded.pushGammaToHardware(2700, 100, 'normal', false);
  assert.equal(seqs.length, 4);
  assert.ok(seqs[3] > seqs[2], `reloaded seq ${seqs[3]} must exceed ${seqs[2]}`);
});

test('fractional kelvin is rounded before it reaches the u32 native argument', async () => {
  const calls = [];
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    invoke: async (cmd, args) => {
      calls.push(args);
      return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
    },
  });
  await ctx.pushGammaToHardware(3400.6, 100, 'normal', false);
  assert.equal(calls[0].kelvin, 3401);
});

test('paused readout is neutral even with Darkroom selected', () => {
  const ctx = loadEngine({ storage: { 'nightlight.effect': '"darkroom"', 'nightlight.enabled': 'false' } });
  ctx.refreshOutput();
  assert.equal(ctx._elements.get('channel-rgb').textContent, 'R 1.000 · G 1.000 · B 1.000');
});

test('reverting to the applied color while another write is in flight is not dropped', async () => {
  const calls = [];
  let release;
  const ok = { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    invoke: async (cmd, args) => {
      calls.push(args.kelvin);
      if (args.kelvin === 3000) await new Promise(r => { release = r; });
      return ok;
    },
  });
  await ctx.pushGammaToHardware(2300, 100, 'normal', false); // A applied
  const pB = ctx.pushGammaToHardware(3000, 100, 'normal', false); // B in flight
  ctx.pushGammaToHardware(2300, 100, 'normal', false); // back to A
  release();
  await pB;
  await new Promise(r => setImmediate(r));
  assert.deepEqual(calls, [2300, 3000, 2300]);
});

test('stopping the 24h preview clears its timer so the curve blur exit works again', () => {
  const ctx = loadEngine();
  ctx.start24hPreview();
  ctx.stop24hPreview();
  assert.equal(vmGet(ctx, 'previewTimer'), 0);
});

test('stepKelvin on the curve changes the warmth in effect now and exits Movie/Darkroom', () => {
  const ctx = loadEngine({ storage: { 'nightlight.enabled': 'false', 'nightlight.effect': '"darkroom"' } });
  const before = ctx.curveAt(ctx.currentMinutes()).kelvin;
  ctx.stepKelvin(-1);
  const after = ctx.curveAt(ctx.currentMinutes()).kelvin;
  assert.ok(after < before || before <= 1200, `${before} -> ${after}`);
  assert.equal(ctx._storage.get('nightlight.effect'), '"normal"');
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');
});

test('timed pauses enable schedule for automatic resume and pauseUntilSunrise toggles off', () => {
  const ctx = loadEngine({ storage: { 'nightlight.enabled': 'false' } });
  ctx.pauseForOneHour();
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), '"1h"');

  ctx.togglePower(false);
  ctx.pauseUntilSunrise();
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), '"sunrise"');

  // Calling pauseUntilSunrise again toggles it off
  ctx.pauseUntilSunrise();
  assert.equal(ctx._storage.get('nightlight.pauseUntil'), '0');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), 'null');
});

test('manual warmth slider switches to Manual and goes down to 1200K without touching the curve', () => {
  const ctx = loadEngine({ storage: { 'nightlight.manualK': '1500' } });
  const curve = JSON.stringify(vmGet(ctx, 'state.points'));
  ctx.bindEvents();
  ctx.syncControlsFromState();
  assert.equal(ctx._elements.get('slider-manual').value, '1500');
  ctx._listeners.get('slider-manual:input')[0]({ target: { value: '1200' } });
  assert.equal(ctx._storage.get('nightlight.manualK'), '1200');
  assert.equal(ctx._storage.get('nightlight.mode'), '"manual"');
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), curve);
});

test('24h preview in Darkroom mode previews the curve rather than locking to red', () => {
  const ctx = loadEngine({ storage: { 'nightlight.effect': '"darkroom"' } });
  ctx.start24hPreview();
  vm.runInContext('state.previewMinutes = 720; refreshOutput();', ctx);
  assert.doesNotMatch(ctx._elements.get('hero-kelvin').innerHTML, /Darkroom/);
  assert.notEqual(ctx._elements.get('channel-rgb').textContent, 'R 1.000 · G 0.000 · B 0.000');
  ctx.stop24hPreview();
});

test('switching to Manual mode rounds mid-fade kelvin to nearest 50K step', () => {
  const ctx = loadEngine();
  ctx.bindEvents();
  // Simulate a fractional mid-fade kelvin returned by evaluateCurrentOutput
  vm.runInContext('const origEval = evaluateCurrentOutput; evaluateCurrentOutput = () => ({ ...origEval(), kelvin: 4123.7 });', ctx);
  ctx._listeners.get('mode-manual:click')[0]();
  assert.equal(ctx._storage.get('nightlight.manualK'), '4100');
  assert.equal(ctx._elements.get('slider-manual').value, '4100');
});

function vmGet(ctx, name) {
  const v = vm.runInContext(name, ctx);
  // Objects from the vm realm fail deepStrictEqual on prototype alone.
  return v && typeof v === 'object' ? JSON.parse(JSON.stringify(v)) : v;
}

// Same numbers as PARITY_KELVIN and the LUT cases in src-tauri/src/main.rs
// (`kelvin_math_matches_the_javascript_side`). Change both together.
test('kelvin math matches the Rust side (kelvinToRgb and buildGammaRamp)', () => {
  const ctx = loadEngine();
  const parity = [
    [1000, 0.267287, 0.000000],
    [1200, 0.338657, 0.000000],
    [1900, 0.518540, 0.000000],
    [2000, 0.538618, 0.055607],
    [2300, 0.593328, 0.200951],
    [2700, 0.656093, 0.349563],
    [3400, 0.746331, 0.540597],
    [4200, 0.829048, 0.699967],
    [5000, 0.897298, 0.823584],
    [6000, 0.968667, 0.947200],
    [6400, 0.993931, 0.989835],
  ];
  for (const [k, g, b] of parity) {
    const rgb = ctx.kelvinToRgb(k);
    assert.equal(rgb.r, 1, `${k}K red`);
    assert.ok(Math.abs(rgb.g - g) < 5e-7, `${k}K green ${rgb.g} vs ${g}`);
    assert.ok(Math.abs(rgb.b - b) < 5e-7, `${k}K blue ${rgb.b} vs ${b}`);
  }
  const cases = [
    [2300, 80, 'normal', [[13158, 7807, 2644], [26317, 15614, 5288], [52428, 31107, 10535]]],
    [3400, 100, 'movie', [[16448, 13636, 11513], [32896, 27272, 23026], [65535, 54332, 45872]]],
    [2700, 50, 'normal', [[8224, 5396, 2875], [16448, 10791, 5750], [32768, 21499, 11454]]],
  ];
  for (const [k, pct, effect, want] of cases) {
    const ramp = ctx.buildGammaRamp(k, pct, effect);
    [64, 128, 255].forEach((i, j) => {
      assert.deepEqual([ramp.r[i], ramp.g[i], ramp.b[i]], want[j], `${k}K ${pct}% ${effect} [${i}]`);
    });
  }
});

test('gamma-status from the native reassert loop clears "Partial" and is ignored when stale', async () => {
  const partial = { applied: true, stale: false, displaysTotal: 2, displaysUpdated: 1, strength: 0, multipliers: [1, 0.59, 0.2], requested: [1, 0.59, 0.2] };
  const ctx = loadEngine({ window: { __TAURI_INTERNALS__: {} }, invoke: async () => partial });
  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  assert.match(ctx.formatDriverStatus(), /Partial 1\/2/);
  const seq = vm.runInContext('hardwareSeq', ctx);

  const full = { ...partial, displaysUpdated: 2, strength: 1 };
  ctx.handleGammaStatus({ seq: seq - 1, result: full });
  assert.match(ctx.formatDriverStatus(), /Partial 1\/2/, 'an event older than the last apply is dropped');

  ctx.handleGammaStatus({ seq, result: full });
  assert.equal(ctx.formatDriverStatus(), 'Win32 GDI SetDeviceGammaRamp (Hardware LUT)');
});

test('gamma-status marks an apply that reached no display as applied once a display recovers', async () => {
  const none = { applied: false, stale: false, displaysTotal: 1, displaysUpdated: 0, strength: 0, multipliers: [1, 1, 1], requested: [1, 0.59, 0.2] };
  let calls = 0;
  const ctx = loadEngine({ window: { __TAURI_INTERNALS__: {} }, invoke: async () => { calls++; return none; } });
  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  assert.match(ctx.formatDriverStatus(), /Software Tint Fallback/);
  const seq = vm.runInContext('hardwareSeq', ctx);
  ctx.handleGammaStatus({ seq, result: { ...none, applied: true, displaysUpdated: 1, strength: 1, multipliers: [1, 0.59, 0.2] } });
  assert.equal(ctx.formatDriverStatus(), 'Win32 GDI SetDeviceGammaRamp (Hardware LUT)');
  const before = calls;
  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  assert.equal(calls, before, 'same colour is not re-sent once the native side reports it applied');
});

test('togglePower resumes in a single click when paused for 1h or until sunrise', () => {
  const ctx = loadEngine();
  ctx.pauseForOneHour();
  assert.equal(ctx.evaluateCurrentOutput().isPaused, true);
  ctx.togglePower();
  assert.equal(ctx.evaluateCurrentOutput().isPaused, false);
  assert.equal(ctx._storage.get('nightlight.pauseUntil'), '0');
  assert.equal(ctx._storage.get('nightlight.pauseMode'), 'null');

  ctx.pauseUntilSunrise();
  assert.equal(ctx.evaluateCurrentOutput().isPaused, true);
  ctx.togglePower();
  assert.equal(ctx.evaluateCurrentOutput().isPaused, false);
});

test('the point warmth slider exits Movie/Darkroom mode and brightness slider clears pause', () => {
  const ctx = loadEngine({
    storage: {
      'nightlight.effect': '"movie"',
      'nightlight.movieUntil': String(Date.now() + 60000),
      'nightlight.enabled': 'false',
    },
  });
  ctx.bindEvents();
  ctx._listeners.get('pe-k:input')[0]({ target: { value: '3000' } });
  assert.equal(ctx._storage.get('nightlight.effect'), '"normal"');
  assert.match(ctx._storage.get('nightlight.points'), /"k":3000/);
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');

  ctx.togglePower(false);
  ctx._listeners.get('slider-brightness:input')[0]({ target: { value: '80' } });
  assert.equal(ctx._storage.get('nightlight.brightness'), '80');
  assert.equal(ctx._storage.get('nightlight.enabled'), 'true');
});

test('previewTint defaults off on native desktop (no double tint) and falls back if hardware fails', () => {
  const webCtx = loadEngine();
  assert.equal(vmGet(webCtx, 'state.previewTint'), true);

  const props = new Map();
  const nativeCtx = loadEngine({ window: { __TAURI_INTERNALS__: {} } });
  nativeCtx.document.documentElement.style.setProperty = (k, v) => props.set(k, v);
  assert.equal(vmGet(nativeCtx, 'state.previewTint'), false);

  nativeCtx.updateWindowPreviewTint(2300, 60, 'normal', false);
  assert.equal(props.get('--tint-alpha'), '0');
  assert.equal(props.get('--dim-alpha'), '0');

  vm.runInContext('state.hardwareActive = false;', nativeCtx);
  nativeCtx.updateWindowPreviewTint(2300, 60, 'normal', false);
  assert.notEqual(props.get('--tint-alpha'), '0');
  assert.notEqual(props.get('--dim-alpha'), '0');
});

test('handleGammaStatus refreshes display list when displaysTotal changes', async () => {
  let listCalls = 0;
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    invoke: async (cmd) => {
      if (cmd === 'list_displays') {
        listCalls++;
        return ['DISPLAY1 (Laptop)', 'DISPLAY2 (HDMI)'];
      }
      return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 0.6, 0.2], requested: [1, 0.6, 0.2] };
    },
  });
  await ctx.pushGammaToHardware(2300, 100, 'normal', false);
  const seq = vmGet(ctx, 'hardwareSeq');
  ctx.handleGammaStatus({
    seq,
    result: { applied: true, stale: false, displaysTotal: 2, displaysUpdated: 2, strength: 1, multipliers: [1, 0.6, 0.2], requested: [1, 0.6, 0.2] },
  });
  await new Promise(r => setImmediate(r));
  assert.equal(listCalls, 1);
  assert.equal(ctx._elements.get('display-list').textContent, 'DISPLAY1 (Laptop), DISPLAY2 (HDMI)');
});

test('resetSettings resets outline and syncs closeToTray to native backend', async () => {
  const calls = [];
  const ctx = loadEngine({
    window: { __TAURI_INTERNALS__: {} },
    storage: { 'nightlight.outline': '"on"', 'nightlight.closeToTray': 'false' },
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      return { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };
    },
  });
  ctx.resetSettings();
  await Promise.resolve();
  assert.equal(ctx._storage.get('nightlight.outline'), '"off"');
  const trayCall = calls.find(c => c.cmd === 'set_close_to_tray');
  assert.ok(trayCall);
  assert.equal(trayCall.args.on, true);
});

/* ---------- 2026-12-13 audit regressions ---------- */

const OK = { applied: true, stale: false, displaysTotal: 1, displaysUpdated: 1, strength: 1, multipliers: [1, 1, 1], requested: [1, 1, 1] };

/** A native page with recorded commands, window listeners and fake interval timers. */
function loadNative({ storage, invoke, rect = true, raf } = {}) {
  const calls = [];
  const winListeners = new Map();
  const timers = new Map();
  let nextTimer = 1;
  const globals = {};
  if (raf) {
    globals.requestAnimationFrame = fn => { raf.queue.push(fn); return raf.queue.length; };
    globals.cancelAnimationFrame = () => {};
  }
  const elements = {};
  if (rect) {
    elements['curve-plot'] = {
      id: 'curve-plot', style: { setProperty() {} }, attrs: new Map(),
      setAttribute() {}, addEventListener() {}, querySelectorAll() { return []; },
      classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 1440, height: 168 }),
    };
  }
  const ctx = loadEngine({
    storage,
    elements,
    globals,
    window: {
      __TAURI_INTERNALS__: {},
      addEventListener(evt, fn) {
        if (!winListeners.has(evt)) winListeners.set(evt, []);
        winListeners.get(evt).push(fn);
      },
    },
    setInterval: fn => { const id = nextTimer++; timers.set(id, fn); return id; },
    clearInterval: id => { timers.delete(id); },
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      return invoke ? invoke(cmd, args) : OK;
    },
  });
  const fireWin = (evt, e = {}) => (winListeners.get(evt) || []).forEach(fn => fn(e));
  const fire = (key, e) => ctx._listeners.get(key).forEach(fn => fn(e));
  const handle = index => ({ dataset: { index: String(index) }, focus() {}, closest: sel => (sel === '.curve-pt' ? handle(index) : null) });
  return { ctx, calls, timers, fireWin, fire, handle };
}

const gammaCmds = calls => calls.filter(c => c.cmd.endsWith('display_gamma')).map(c => c.cmd.replace('_display_gamma', ''));
const settle = () => new Promise(r => setImmediate(r));

test('pausing after "6500K at 100%" still sends the restore, and resuming sends an apply', async () => {
  const { ctx, calls } = loadNative();
  await ctx.pushGammaToHardware(6500, 100, 'normal', false);
  await ctx.pushGammaToHardware(6500, 100, 'normal', true);
  await ctx.pushGammaToHardware(6500, 100, 'normal', false);
  assert.deepEqual(gammaCmds(calls), ['apply', 'restore', 'apply']);
});

test('a failed warm apply between two pauses does not let the second pause be skipped', async () => {
  const { ctx, calls } = loadNative({
    invoke: cmd => { if (cmd === 'apply_display_gamma') throw new Error('GDI'); return OK; },
  });
  await ctx.pushGammaToHardware(6500, 100, 'normal', true);
  await ctx.pushGammaToHardware(3000, 100, 'normal', false);
  await ctx.pushGammaToHardware(6500, 100, 'normal', true);
  assert.deepEqual(gammaCmds(calls), ['restore', 'apply', 'restore']);
});

test('reopening the window after the movie timer ran out ends Movie Mode instead of renewing it', () => {
  const ctx = loadEngine({
    storage: { 'nightlight.effect': '"movie"', 'nightlight.movieUntil': String(Date.now() - 1000) },
  });
  ctx.applyEffect(vmGet(ctx, 'state.effect'), false, { preserveTimer: true, refresh: false });
  assert.equal(vmGet(ctx, 'state.effect'), 'normal');
  assert.equal(vmGet(ctx, 'state.movieUntil'), 0);

  // Before expiry the same timer carries on, unchanged.
  const until = Date.now() + 30 * 60000;
  const running = loadEngine({ storage: { 'nightlight.effect': '"movie"', 'nightlight.movieUntil': String(until) } });
  running.applyEffect('movie', false, { preserveTimer: true, refresh: false });
  assert.equal(vmGet(running, 'state.movieUntil'), until);
  // Only the Movie button starts a fresh 2.5 h.
  running.applyEffect('movie', false);
  assert.ok(vmGet(running, 'state.movieUntil') > until);
});

test('pause until morning lands on the curve morning across daylight-saving changes', () => {
  const tz = process.env.TZ;
  process.env.TZ = 'Australia/Sydney';
  try {
    const ctx = loadEngine();
    for (const [y, m, d] of [[2026, 9, 3], [2026, 3, 4], [2026, 11, 12]]) {
      const t = ctx.nextMorning(new Date(y, m, d, 22, 0));
      assert.equal(t.getDate(), d + 1, `${y}-${m + 1}-${d}`);
      assert.equal(t.getHours() * 60 + t.getMinutes(), 420, `${y}-${m + 1}-${d}: ${t.getHours()}:${t.getMinutes()}`);
    }
  } finally {
    if (tz === undefined) delete process.env.TZ; else process.env.TZ = tz;
  }
});

test('clicking a point without moving it keeps Manual, pause and Movie as they were', () => {
  const { ctx, fire, fireWin, handle } = loadNative({
    storage: {
      'nightlight.mode': '"manual"',
      'nightlight.enabled': 'false',
      'nightlight.effect': '"movie"',
      'nightlight.movieUntil': String(Date.now() + 60000),
    },
  });
  ctx.bindEvents();
  fire('curve-container:pointerdown', { button: 0, target: handle(1), preventDefault() {} });
  fireWin('pointerup');
  assert.equal(vmGet(ctx, 'state.selectedPoint'), 1, 'the click selects the point');
  assert.equal(vmGet(ctx, 'state.mode'), 'manual');
  assert.equal(vmGet(ctx, 'state.enabled'), false);
  assert.equal(vmGet(ctx, 'state.effect'), 'movie');
});

test('a time already taken by another point is refused without leaving Manual', () => {
  const { ctx, fire } = loadNative({ storage: { 'nightlight.mode': '"manual"' } });
  ctx.bindEvents();
  vm.runInContext('state.selectedPoint = 1;', ctx);
  const before = JSON.stringify(vmGet(ctx, 'state.points'));
  fire('pe-time:change', { target: { value: '07:00' } });
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), before);
  assert.equal(vmGet(ctx, 'state.mode'), 'manual');
});

test('a point drag saves the schedule once on release, and a cancelled drag puts the point back', async () => {
  const { ctx, calls, fire, fireWin, handle } = loadNative();
  ctx.bindEvents();
  const scheduleCalls = () => calls.filter(c => c.cmd === 'set_schedule').length;
  ctx.refreshOutput(); // the page's first save, as at startup
  const original = JSON.stringify(vmGet(ctx, 'state.points'));
  const base = scheduleCalls();

  fire('curve-container:pointerdown', { button: 0, target: handle(1), preventDefault() {} });
  for (let x = 1100; x < 1160; x += 5) fireWin('pointermove', { clientX: x, clientY: 60 });
  assert.equal(scheduleCalls(), base, 'nothing is saved while dragging');
  fireWin('pointercancel');
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), original, 'cancel rolls back');
  assert.equal(vmGet(ctx, 'state.previewing'), false);
  assert.equal(scheduleCalls(), base, 'a cancelled drag saves nothing');

  fire('curve-container:pointerdown', { button: 0, target: handle(1), preventDefault() {} });
  for (let x = 1100; x < 1160; x += 5) fireWin('pointermove', { clientX: x, clientY: 60 });
  fireWin('pointerup');
  await settle();
  assert.notEqual(JSON.stringify(vmGet(ctx, 'state.points')), original);
  assert.equal(scheduleCalls(), base + 1, 'one save per completed drag');
});

test('releasing a point uses the last position even if its animation frame has not run yet', () => {
  const raf = { queue: [] };
  const { ctx, fire, fireWin, handle } = loadNative({ raf });
  ctx.bindEvents();
  fire('curve-container:pointerdown', { button: 0, target: handle(1), preventDefault() {} });
  fireWin('pointermove', { clientX: 1200, clientY: 60 });
  assert.equal(raf.queue.length, 1, 'the move waits for a frame');
  fireWin('pointerup');
  assert.ok(vmGet(ctx, 'state.points').some(p => p.t === 1200), 'the final position was applied');
});

test('pressing P mid-drag drops the drag, and the preview leaves no timer running', () => {
  const { ctx, timers, fire, fireWin, handle } = loadNative();
  ctx.bindEvents();
  const original = JSON.stringify(vmGet(ctx, 'state.points'));
  fire('curve-container:pointerdown', { button: 0, target: handle(1), preventDefault() {} });
  fireWin('pointermove', { clientX: 1200, clientY: 60 });
  ctx.start24hPreview();
  fireWin('pointerup');
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), original);
  for (let i = 0; i < 120 && timers.size; i++) [...timers.values()].forEach(fn => fn());
  assert.equal(timers.size, 0, 'no orphan interval');
  assert.equal(vmGet(ctx, 'state.previewing'), false);

  // A second playback, stopped early, also cleans up.
  ctx.start24hPreview();
  ctx.stop24hPreview();
  assert.equal(timers.size, 0);
});

test('pausing during preview playback ends it, so no later frame overrides the restore', async () => {
  const { ctx, calls, timers } = loadNative();
  ctx.start24hPreview();
  await settle();
  ctx.togglePower(false);
  await settle();
  assert.equal(timers.size, 0);
  assert.equal(vmGet(ctx, 'state.previewing'), false);
  assert.equal(gammaCmds(calls).at(-1), 'restore');
  ctx.start24hPreview();
  ctx.stop24hPreview();
  ctx.pauseForOneHour();
  ctx.start24hPreview();
  ctx.pauseUntilSunrise();
  assert.equal(timers.size, 0);
});

test('slider sweeps change the screen live but save the schedule once, on release', async () => {
  const { ctx, calls, fire } = loadNative();
  ctx.bindEvents();
  const scheduleCalls = () => calls.filter(c => c.cmd === 'set_schedule').length;
  const base = scheduleCalls();
  for (const v of ['3000', '3100', '3200', '3300']) fire('pe-k:input', { target: { value: v } });
  for (const v of ['70', '75', '80']) fire('slider-brightness:input', { target: { value: v } });
  assert.equal(scheduleCalls(), base);
  fire('pe-k:change', {});
  fire('slider-brightness:change', {});
  await settle();
  assert.equal(scheduleCalls(), base + 1, 'one save carries both changes');
  const cfg = calls.filter(c => c.cmd === 'set_schedule').at(-1).args.config;
  assert.equal(cfg.brightness, 80);
});

/* ---------- 2026-12-13 fix-review regressions ---------- */

test('a late status event for an old restore cannot make the next pause be skipped', async () => {
  let releaseApply;
  const { ctx, calls } = loadNative({
    invoke: async cmd => {
      if (cmd === 'restore_display_gamma') return { ...OK, displaysTotal: 2, displaysUpdated: 1 };
      if (cmd === 'apply_display_gamma') {
        await new Promise(r => { releaseApply = r; });
        return { ...OK, applied: false, displaysUpdated: 0, strength: 0 };
      }
      return OK;
    },
  });
  await ctx.pushGammaToHardware(6500, 100, 'normal', true); // pause, 1 of 2 restored
  const restoreSeq = calls.at(-1).args.seq;
  const applying = ctx.pushGammaToHardware(3000, 100, 'normal', false); // reply held
  await settle();
  // Rust's retry finishes the old restore and reports it while the apply is pending.
  ctx.handleGammaStatus({ seq: restoreSeq, result: { ...OK, displaysTotal: 2, displaysUpdated: 2 } });
  ctx.pushGammaToHardware(6500, 100, 'normal', true); // pause again
  releaseApply();
  await applying;
  await settle();
  assert.deepEqual(gammaCmds(calls), ['restore', 'apply', 'restore']);
});

test('pressing H during a point drag keeps the pause after release', async () => {
  const { ctx, calls, fire, fireWin, handle } = loadNative();
  ctx.bindEvents();
  const original = JSON.stringify(vmGet(ctx, 'state.points'));
  fire('curve-container:pointerdown', { button: 0, pointerId: 1, target: handle(1), preventDefault() {} });
  fireWin('pointermove', { pointerId: 1, clientX: 1200, clientY: 60 });
  ctx.pauseForOneHour();
  fireWin('pointerup', { pointerId: 1, clientX: 1210, clientY: 60 });
  ctx.refreshOutput(); // a later schedule tick
  await settle();
  assert.ok(vmGet(ctx, 'state.pauseUntil') > Date.now(), 'still paused');
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), original, 'the drag was dropped');
  assert.equal(gammaCmds(calls).at(-1), 'restore');
  const saved = calls.filter(c => c.cmd === 'set_schedule').at(-1).args.config;
  assert.ok(saved.pauseUntil > Date.now(), 'the pause reached the native schedule');
});

test('a drag ends where its own pointer is released, and other pointers are ignored', () => {
  const raf = { queue: [] };
  const { ctx, fire, fireWin, handle } = loadNative({ raf });
  ctx.bindEvents();
  fire('curve-container:pointerdown', { button: 0, pointerId: 1, target: handle(1), preventDefault() {} });
  fireWin('pointermove', { pointerId: 1, clientX: 1200, clientY: 60 });
  fireWin('pointermove', { pointerId: 2, clientX: 1300, clientY: 60 }); // another finger
  fireWin('pointerup', { pointerId: 2, clientX: 1300, clientY: 60 });
  assert.notEqual(vmGet(ctx, 'state.points').some(p => p.t === 1300), true);
  fireWin('pointerup', { pointerId: 1, clientX: 1230, clientY: 60 });
  const ts = vmGet(ctx, 'state.points').map(p => p.t);
  assert.ok(ts.includes(1230), `released at 1230, got ${ts}`);

  // A click (no move) never shifts the point, even if the release is a pixel off.
  const before = JSON.stringify(vmGet(ctx, 'state.points'));
  fire('curve-container:pointerdown', { button: 0, pointerId: 3, target: handle(0), preventDefault() {} });
  fireWin('pointerup', { pointerId: 3, clientX: 3, clientY: 3 });
  assert.equal(JSON.stringify(vmGet(ctx, 'state.points')), before);
});

test('a schedule tick between two slider inputs saves nothing until release', async () => {
  const { ctx, calls, fire } = loadNative();
  ctx.bindEvents();
  ctx.refreshOutput();
  await settle();
  const scheduleCalls = () => calls.filter(c => c.cmd === 'set_schedule').length;
  const base = scheduleCalls();
  fire('slider-brightness:input', { target: { value: '65' } });
  ctx.refreshOutput(); // schedule tick
  fire('slider-brightness:input', { target: { value: '70' } });
  assert.equal(scheduleCalls(), base);
  fire('slider-brightness:change', {});
  await settle();
  assert.equal(scheduleCalls(), base + 1);
  assert.equal(calls.filter(c => c.cmd === 'set_schedule').at(-1).args.config.brightness, 70);
});
