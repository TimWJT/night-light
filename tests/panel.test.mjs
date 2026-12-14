import test from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { readFileSync } from 'node:fs';
import * as curve from '../src/curve.js';
import * as output from '../src/output.js';

// Exercise the real event handlers with a deterministic clock and a recording IPC boundary.
function panel(saved = null) {
  const elements = new Map(),
    calls = [],
    listeners = {},
    timers = [],
    storage = new Map();
  let now = 1700000000000;
  class Clock extends Date {
    constructor(...args) {
      super(...(args.length ? args : [now]));
    }
    static now() {
      return now;
    }
  }
  function element() {
    const classes = new Set();
    return {
      value: '',
      textContent: '',
      hidden: false,
      children: [],
      dataset: {},
      style: { setProperty() {} },
      classList: {
        toggle(name, on) {
          if (on ?? !classes.has(name)) classes.add(name);
          else classes.delete(name);
          return classes.has(name);
        },
        contains: (name) => classes.has(name),
      },
      setAttribute() {},
      setPointerCapture() {},
      focus() {},
      append() {},
      remove() {},
      addEventListener() {},
      querySelectorAll: () => [],
      clientWidth: 400,
      clientHeight: 100,
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 400, height: 100 }),
    };
  }
  function get(selector) {
    if (!elements.has(selector)) elements.set(selector, element());
    return elements.get(selector);
  }
  const id = (name) => get('#' + name);
  id('snooze').hidden = true;
  id('resetSchedule').textContent = 'Reset schedule';
  id('resetColours').textContent = 'Reset brightness';
  const nodes = [],
    plateaus = [];
  id('marks').append = (b) => {
    if (b.className?.includes('plateau')) plateaus.push(b);
    else nodes.push(b);
  };
  const sandbox = {
    ...curve,
    ...output,
    Date: Clock,
    console,
    structuredClone,
    localStorage: { getItem: (key) => storage.get(key), setItem: (k, v) => storage.set(k, v) },
    window: { __TAURI_INTERNALS__: {}, addEventListener: (k, fn) => (listeners[k] = fn) },
    document: {
      querySelector: get,
      querySelectorAll: () => [],
      createElement: element,
      addEventListener() {},
      hidden: true,
    },
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === 'get_schedule') return saved;
      return { applied: true, displaysTotal: 1, displaysUpdated: 1 };
    },
    listen: (name, fn) => (listeners[name] = fn),
    check: async () => null,
    cancelAnimationFrame() {},
    setInterval(fn, ms) {
      if (ms === 1000) listeners.tick = fn;
      return fn;
    },
    clearInterval(fn) {
      if (listeners.tick === fn) listeners.tick = null;
    },
    setTimeout(fn, ms) {
      const t = { fn, at: now + ms };
      timers.push(t);
      return t;
    },
    clearTimeout(t) {
      if (t) t.done = true;
    },
  };
  const context = vm.createContext(sandbox);
  const js = readFileSync(new URL('../src/main.js', import.meta.url), 'utf8').replace(
    /^import .*?;$/gm,
    '',
  );
  vm.runInContext(js, context);
  function advance(ms) {
    now += ms;
    for (const t of timers)
      if (!t.done && t.at <= now) {
        t.done = true;
        t.fn();
      }
    listeners.tick?.();
  }
  return { id, nodes, plateaus, calls, advance, listeners, run: (code) => vm.runInContext(code, context) };
}
const settle = () => new Promise((resolve) => setImmediate(resolve));
test('cancel and release respect pointer ownership and only committed edits reach the tray', async () => {
  const { id, nodes, calls, run } = panel();
  await settle();
  const node = nodes[0],
    start = { button: 0, pointerId: 2, clientX: 100, clientY: 100, preventDefault() {} };
  node.onpointerdown(start);
  id('plot').onpointermove({ ...start, pointerId: 1, clientX: 110 });
  assert.equal(run('points[0].t'), 300);
  id('plot').onpointermove({ ...start, clientX: 110 });
  assert.equal(run('points[0].t'), 336);
  node.onpointercancel();
  assert.equal(run('points[0].t'), 300);
  node.onpointerdown(start);
  node.onpointerup({ ...start, clientX: 115, clientY: 125 });
  await settle();
  const saves = calls.filter((c) => c.cmd === 'set_schedule');
  assert.equal(saves.length, 2);
  assert.equal(saves[1].args.config.points[0].t, 354);
  assert.equal(saves[1].args.config.points[0].k, 1200);
});
test('timed off persists a resumable schedule and restores after expiry', async () => {
  const { run, advance, calls } = panel();
  await settle();
  run('turnOff(1.5)');
  await settle();
  const config = calls.filter((c) => c.cmd === 'set_schedule').at(-1).args.config;
  assert.ok(config.enabled);
  assert.equal(config.pauseUntil, 1700005400000);
  advance(5399999);
  assert.equal(run('enabled'), false);
  advance(1);
  assert.equal(run('enabled'), true);
  assert.equal(run('resumeAt'), 0);
});
test('slider saves once on release even if a schedule tick fires during the sweep', async () => {
  const { id, calls, listeners } = panel();
  await settle();
  const b = id('brightness');
  for (const value of [90, 80, 70]) {
    b.value = value;
    b.oninput({});
    listeners['schedule-tick']();
  }
  await b.onchange();
  const saves = calls.filter((c) => c.cmd === 'set_schedule');
  assert.deepEqual(
    saves.map((c) => c.args.config.brightness),
    [100, 70],
  );
});
test('reset confirmation expires at 2500 ms and both reset actions can be reversed', () => {
  const { id, advance, run } = panel();
  run('remove(points[0])');
  const reset = id('resetSchedule');
  reset.onclick();
  advance(2499);
  assert.equal(reset.textContent, 'Confirm');
  advance(1);
  assert.equal(reset.textContent, 'Reset schedule');
  assert.equal(run('points.length'), 4);
  reset.onclick();
  reset.onclick();
  assert.equal(run('points.length'), 5);
  reset.onclick();
  assert.equal(run('points.length'), 4);
  id('brightness').value = 52;
  const colours = id('resetColours');
  colours.onclick();
  colours.onclick();
  assert.equal(id('brightness').value, 100);
  colours.onclick();
  assert.equal(id('brightness').value, 52);
});
test('the saved schedule.json wins over the page copy, and tray changes show at once', async () => {
  const saved = {
    mode: 'curve',
    points: [
      { t: 120, k: 2000 },
      { t: 600, k: 6500 },
    ],
    brightness: 64,
    enabled: true,
    pauseUntil: 1700003600000,
    keepOnClose: true,
    closeToTray: false,
  };
  const { id, run, listeners } = panel(saved);
  await settle();
  assert.equal(run('points.length'), 2);
  assert.equal(id('brightness').value, 64);
  assert.equal(run('enabled'), false);
  assert.equal(run('resumeAt'), 1700003600000);
  assert.equal(run('keep'), true);
  assert.equal(run('closeTray'), false);
  listeners['schedule-changed']({ payload: { enabled: true, pauseUntil: 0 } });
  assert.equal(run('enabled'), true);
  assert.equal(run('resumeAt'), 0);
  listeners['schedule-changed']({ payload: { enabled: false, pauseUntil: 0 } });
  assert.equal(run('enabled'), false);
  assert.equal(run('resumeAt'), 0);
});
test('dragging a flat plateau moves both endpoints together and cancel restores both', async () => {
  const { id, plateaus, run } = panel();
  await settle();
  // Default schedule has day plateau (points[1]=09:00 6500K, points[2]=16:00 6500K) first.
  const day = plateaus[0];
  const start = { button: 0, pointerId: 7, clientX: 200, clientY: 10, preventDefault() {} };
  day.onpointerdown(start);
  id('plot').onpointermove({ ...start, clientY: 30 });
  assert.equal(run('points[1].k'), run('points[2].k'));
  assert.ok(run('points[1].k') < 6000);
  day.onpointercancel();
  assert.equal(run('points[1].k'), 6500);
  assert.equal(run('points[2].k'), 6500);
});
