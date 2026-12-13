export const wrapDay = (m) => ((m % 1440) + 1440) % 1440;
export const clamp = (a, b, c) => Math.max(b, Math.min(a, c));
export const schedule = (day = 6500, eve = 3400, night = 2300) =>
  [
    [300, night],
    [540, day],
    [960, day],
    [1170, eve],
    [1350, night],
  ].map(([t, k]) => ({ t, k }));
export function makeCurve(nodes) {
  const n = nodes.length;
  const spans = nodes.map((p, i) => wrapDay(nodes[(i + 1) % n].t - p.t) || 1440);
  const slopes = nodes.map((p, i) => (nodes[(i + 1) % n].k - p.k) / spans[i]);
  const tangent = slopes.map((s, i) => {
    const j = (i + n - 1) % n,
      prev = slopes[j];
    if (prev * s <= 0) return 0;
    const a = 2 * spans[i] + spans[j],
      b = spans[i] + 2 * spans[j];
    return (a + b) / (a / prev + b / s);
  });
  return (t) => {
    const next = nodes.findIndex((p) => p.t > wrapDay(t)),
      j = next < 0 ? 0 : next,
      i = (j + n - 1) % n;
    const h = spans[i],
      u = wrapDay(t - nodes[i].t) / h,
      v = 1 - u;
    return (
      nodes[i].k +
      (nodes[j].k - nodes[i].k) * u * u * (3 - 2 * u) +
      h * u * v * (v * tangent[i] - u * tangent[j])
    );
  };
}

export function multipliers(k) {
  const angle = (clamp((k - 1200) / 5300, 0, 1) * Math.PI) / 2;
  return [1, Math.sin(angle), 1 - Math.cos(angle)];
}

export function loadCurve(read) {
  const saved = read('points');
  if (Array.isArray(saved)) {
    const pts = [];
    for (const p of saved) {
      if (!Number.isFinite(p?.t) || !Number.isFinite(p.k)) continue;
      const t = clamp(p.t, 0, 1439);
      if (pts.some((q) => Math.abs(q.t - t) < 1)) continue;
      pts.push({ t, k: clamp(p.k, 1200, 6500) });
      if (pts.length === 12) break;
    }
    if (pts.length) return pts.sort((a, b) => a.t - b.t);
  }
  const legacy = (key, value) => (Number.isFinite(read(key)) ? clamp(read(key), 1200, 6500) : value);
  const pts = schedule(legacy('dayK', 6500), legacy('sunsetK', 3400), legacy('nightK', 2300));
  const wake = read('wakeTime');
  if (Number.isFinite(wake)) {
    pts[1].t = clamp(wake, 4, 11) * 60;
    pts[0].t = pts[1].t - 120;
  }
  return pts;
}
