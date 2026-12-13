import test from 'node:test';
import assert from 'node:assert/strict';
import { schedule, loadCurve, makeCurve, multipliers } from '../src/curve.js';
import { displayQueue, scheduleWriter } from '../src/output.js';

const saved = (values) => loadCurve((k) => values[k]);
test('default schedule and old sunset settings', () => {
  assert.deepEqual(saved({}), schedule());
  assert.deepEqual(saved({ dayK: 6100, nightK: 1600, sunsetK: 2900, wakeTime: 8 }), [
    { t: 360, k: 1600 },
    { t: 480, k: 6100 },
    { t: 960, k: 6100 },
    { t: 1170, k: 2900 },
    { t: 1350, k: 1600 },
  ]);
});
test('saved nodes retain fractional coordinates and ignore obsolete fade handles', () => {
  assert.deepEqual(
    saved({
      points: [
        null,
        { t: 61.2, k: 2300.3, ease: 'linear', fade: 60 },
        { t: 61.5, k: 6500 },
        { t: 0, k: 0 },
        { t: 22, k: Infinity },
      ],
    }),
    [
      { t: 0, k: 1200 },
      { t: 61.2, k: 2300.3 },
    ],
  );
  assert.equal(saved({ points: Array.from({ length: 30 }, (_, t) => ({ t, k: 3000 })) }).length, 12);
});
for (let n = 1; n <= 12; n++)
  test('smooth periodic curve with ' + n + ' points stays within adjacent values', () => {
    const pts = Array.from({ length: n }, (_, i) => ({
      t: 5.5 + i * 113,
      k: 1200 + ((i * 3550) % 5300),
    }));
    const curve = makeCurve(pts);
    for (const p of pts) {
      assert.equal(curve(p.t), p.k);
      const left = (p.k - curve(p.t - 0.001)) / 0.001,
        right = (curve(p.t + 0.001) - p.k) / 0.001;
      assert.ok(Math.abs(left - right) < 0.01);
    }
    for (let t = 0; t < 1440; t++) {
      const next = pts.findIndex((p) => p.t > t);
      const j = next < 0 ? 0 : next;
      const lo = pts[(j + n - 1) % n].k,
        hi = pts[j].k;
      assert.ok(curve(t) >= Math.min(lo, hi) && curve(t) <= Math.max(lo, hi));
      assert.equal(curve(t), curve(t + 1440));
    }
  });
test('descending through the evening node does not stop at a shelf', () => {
  const curve = makeCurve(schedule());
  assert.ok(curve(1169) > 3401 && curve(1171) < 3399);
  assert.equal(curve(720), 6500);
});
test('warmth runs continuously from red-only to neutral with equal RGB travel', () => {
  assert.deepEqual(multipliers(1200), [1, 0, 0]);
  let previous = multipliers(1200);
  for (let i = 1; i <= 100; i++) {
    const rgb = multipliers(1200 + i * 53);
    assert.ok(rgb.every((v, j) => v >= previous[j] && v <= 1));
    assert.ok(
      Math.abs(Math.hypot(...rgb.map((v, j) => v - previous[j])) - 2 * Math.sin(Math.PI / 400)) < 1e-10,
    );
    previous = rgb;
  }
  assert.ok(previous.every((v) => Math.abs(v - 1) < 1e-12));
});
function harness(fn = async () => ({ applied: true })) {
  const calls = [],
    reports = [];
  const queue = displayQueue(
    async (cmd, args) => {
      calls.push({ cmd, args });
      return fn(calls.length);
    },
    (result) => reports.push(result),
  );
  return { calls, reports, queue };
}
test('neutral apply, restore, and resume remain distinct and duplicate commands are coalesced', async () => {
  const { queue, calls } = harness();
  for (const on of [true, true, false, false, true]) await queue.set(6500, 100, on);
  assert.deepEqual(
    calls.map((c) => c.cmd),
    ['apply_display_gamma', 'restore_display_gamma', 'apply_display_gamma'],
  );
  assert.ok(calls[2].args.seq > calls[1].args.seq);
  assert.equal(calls[0].args.effect, 'curve');
});
test('failed writes retry and fractional values never reach u32 IPC', async () => {
  const { queue, calls } = harness(async (n) => {
    if (n === 1) throw Error();
    return { applied: true };
  });
  for (let i = 0; i < 3; i++) await queue.set(2345.6, 88, true);
  assert.equal(calls.length, 2);
  assert.equal(calls[0].args.kelvin, 2346);
});
test('in-flight writes do not suppress returning to the previous setting', async () => {
  const latch = Promise.withResolvers();
  const { queue, calls } = harness((n) => (n === 2 ? latch.promise : { applied: true }));
  await queue.set(2300, 100, true);
  queue.set(3400, 100, true);
  queue.set(5000, 100, true);
  queue.set(2300, 100, true);
  latch.resolve({ applied: true });
  await queue.flush();
  assert.deepEqual(
    calls.map((c) => c.args.kelvin),
    [2300, 3400, 2300],
  );
});
test('late recovery events cannot override the latest restore', async () => {
  const { queue, calls, reports } = harness();
  await queue.set(5400, 80, true);
  await queue.set(5400, 80, false);
  queue.status({ seq: calls[0].args.seq, result: { applied: false } });
  assert.equal(reports.length, 2);
  queue.status({ seq: calls[1].args.seq, result: { applied: false } });
  await queue.set(5400, 80, false);
  assert.equal(calls.length, 3);
});
test('schedule saves serialize, keep the latest change and retry a failed save', async () => {
  const calls = [],
    errors = [],
    latch = Promise.withResolvers();
  const push = scheduleWriter(
    async (_, args) => {
      calls.push(args.config);
      if (calls.length === 1) await latch.promise;
      if (calls.length === 2) throw Error();
    },
    () => errors.push(true),
  );
  const writes = [1, 2, 3].map((i) => push({ i }));
  latch.resolve();
  await Promise.all(writes);
  await push({ i: 3 });
  await push({ i: 3 });
  assert.deepEqual(calls, [{ i: 1 }, { i: 3 }, { i: 3 }]);
  assert.equal(errors.length, 1);
});
