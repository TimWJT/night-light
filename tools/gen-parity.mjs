// Regenerate with node tools/gen-parity.mjs after updating src/curve.js.
import { writeFileSync } from 'node:fs';
import { makeCurve, schedule } from '../src/curve.js';

const cases = [
  schedule(),
  [
    { t: 10.5, k: 1200 },
    { t: 243, k: 1880.2 },
    { t: 635.6, k: 6500 },
    { t: 1300, k: 3400 },
  ],
  [
    { t: 60, k: 5500 },
    { t: 61, k: 2100 },
    { t: 1200, k: 1750 },
  ],
  [{ t: 500, k: 3800 }],
];
const fixtures = cases.map((points) => {
  const at = makeCurve(points);
  const values = Array.from({ length: 144 }, (_, i) => Math.round(at(i * 10)));
  return JSON.stringify({ points, values });
});
writeFileSync(
  new URL('../src-tauri/src/smooth-parity.json', import.meta.url),
  '[\n' + fixtures.join(',\n') + '\n]\n',
);
