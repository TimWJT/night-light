import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { check } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { schedule, loadCurve, makeCurve, clamp, multipliers, wrapDay } from './curve.js';
import { displayQueue, scheduleWriter } from './output.js';

const native = '__TAURI_INTERNALS__' in window;
function read(key, fallback) {
  try {
    return JSON.parse(localStorage.getItem('nightlight.' + key)) ?? fallback;
  } catch {
    return fallback;
  }
}
function store(key, value) {
  try {
    localStorage.setItem('nightlight.' + key, JSON.stringify(value));
  } catch {
    notify('Could not save settings');
  }
}
function formatMinutes(min) {
  const m = wrapDay(Math.round(min));
  return [Math.floor(m / 60), m % 60].map((x) => String(x).padStart(2, '0')).join(':');
}
function currentMinutes(d = new Date()) {
  return d.getHours() * 60 + d.getMinutes();
}
let keep = !!read('keepOnClose', false),
  closeTray = !!read('closeToTray', true),
  updates = !!read('updateOnStart', true);
let sliding = false,
  slideTimeout,
  lastLocal = '';
const output = displayQueue(invoke, (result) => {
  const warning = !result?.applied
    ? 'Display adjustment failed'
    : result.displaysTotal > result.displaysUpdated
      ? 'Some displays unavailable'
      : result.strength < 0.999
        ? 'Display limited the filter strength'
        : '';
  id('hardware').textContent = warning || 'Connected displays: ' + result.displaysTotal;
  id('settings').title = warning || 'Settings';
  id('settings').classList.toggle('warning', !!warning);
});
const pushSchedule = scheduleWriter(invoke, () => notify('Schedule save failed'));
async function persist() {
  if (drag || sliding) return;
  const config = {
    mode: 'curve',
    points,
    brightness: +id('brightness').value,
    enabled: enabled || resumeAt > 0,
    pauseUntil: resumeAt,
    effect: 'normal',
    keepOnClose: keep,
    closeToTray: closeTray,
  };
  const json = JSON.stringify(config);
  if (json !== lastLocal) {
    for (const [key, value] of Object.entries(config)) store(key, value);
    lastLocal = json;
  }
  if (native) await pushSchedule(config);
}
function setSwitch(key, state) {
  id(key).classList.toggle('on', state);
  id(key).setAttribute('aria-checked', state);
}
function finishSlider() {
  clearTimeout(slideTimeout);
  sliding = false;
  return persist();
}
const $ = (s) => document.querySelector(s),
  id = (s) => $('#' + s),
  click = (s, f) => (id(s).onclick = f),
  clock = formatMinutes;

let points = loadCurve(read),
  enabled = !!read('enabled', true),
  drag = null,
  historyStack = [],
  future = [],
  timeout;
const plot = id('plot'),
  tip = id('tip'),
  y = (k) => 100 - (k - 1200) / 53,
  x = (t) => t / 14.4;
const nameOf = (k) =>
  k < 1550
    ? 'Deep red'
    : k >= 6000
      ? 'Daylight'
      : k >= 4500
        ? 'Cool white'
        : k >= 3500
          ? 'Soft white'
          : k >= 2600
            ? 'Warm white'
            : k >= 1800
              ? 'Candlelight'
              : 'Ember';
function status() {
  const t = currentMinutes();

  id('clock').textContent = clock(t);
  id('clock').style.left = x(t) + '%';

  $('footer').classList.toggle('off', !enabled);
  plot.classList.toggle('off', !enabled);
  for (const el of document.querySelectorAll('footer button,footer input')) el.disabled = !enabled;
  id('power').setAttribute('aria-pressed', enabled);
  id('power').title =
    (enabled ? 'Turn Night Light off' : 'Turn Night Light on') + ' · Right-click for timed options';
}
// Equal vertical steps travel equal distances through RGB from red to white.
let displayed = null,
  frame;
function tint(k) {
  cancelAnimationFrame(frame);
  const graph = id('graph');
  if (native) {
    const from = displayed ?? k;
    const brightness = +id('brightness').value;
    if (!enabled || from === k || drag || document.hidden) {
      displayed = enabled ? k : null;
      output.set(k, brightness, enabled);
      return;
    }
    const begin = performance.now();
    function transition(now) {
      const u = clamp((now - begin) / 380, 0, 1);
      displayed = u === 1 ? k : from + (k - from) * (1 - (1 - u) ** 3);
      output.set(displayed, brightness, true);
      if (u < 1) frame = requestAnimationFrame(transition);
    }
    frame = requestAnimationFrame(transition);
    return;
  }
  if (!enabled) {
    graph.style.filter = '';
    displayed = null;
    return;
  }
  const target = multipliers(k),
    start = displayed || target,
    begin = performance.now();
  const duration = drag ? 70 : 380;
  graph.style.filter = 'url(#tint)';
  function animate(now) {
    const u = clamp((now - begin) / duration, 0, 1),
      mix = 1 - (1 - u) ** 3;
    displayed = start.map((s, i) => s + (target[i] - s) * mix);
    const [r, g, b] = displayed;
    id('channels').setAttribute(
      'values',
      [r, 0, 0, 0, 0, 0, g, 0, 0, 0, 0, 0, b, 0, 0, 0, 0, 0, 1, 0].join(' '),
    );
    if (u < 1) frame = requestAnimationFrame(animate);
  }
  animate(begin);
}
function roundK(k) {
  return Math.round(k / 50) * 50;
}
let svgEls = null;
function ensureGraph() {
  if (svgEls) return svgEls;
  const g = id('graph');
  g.innerHTML =
    '<defs><linearGradient id="curveColor" gradientUnits="userSpaceOnUse" x1="0" x2="0" y1="0" y2="100"><stop offset="78%" stop-color="#ffb57e"/><stop offset="100%" stop-color="#ff4949"/></linearGradient></defs>' +
    '<path id="gFill" fill="#392e2a"/>' +
    '<path d="M0 0H1440M0 50H1440M0 100H1440M360 0V100M720 0V100M1080 0V100" vector-effect="non-scaling-stroke" stroke="#494046" stroke-dasharray="3 6"/>' +
    '<path id="gNow" stroke="#b2a6a1" stroke-dasharray="4 4" vector-effect="non-scaling-stroke"/>' +
    '<path id="gStroke" fill="none" stroke="url(#curveColor)" stroke-width="3" vector-effect="non-scaling-stroke"/>' +
    '<line id="gHi1" stroke="#ffffff" stroke-width="4.5" vector-effect="non-scaling-stroke" opacity="0.72" hidden/>' +
    '<line id="gHi2" stroke="#ffffff" stroke-width="4.5" vector-effect="non-scaling-stroke" opacity="0.72" hidden/>';
  const q = (sel) => g.querySelector?.(sel);
  const fill = q('#gFill');
  if (fill) {
    svgEls = {
      fill,
      now: q('#gNow'),
      stroke: q('#gStroke'),
      hi1: q('#gHi1'),
      hi2: q('#gHi2'),
    };
  }
  return svgEls;
}
function setHiLine(el, x1, x2, py, visible) {
  if (!el) return;
  el.hidden = !visible;
  if (!visible) return;
  el.setAttribute('x1', x1);
  el.setAttribute('x2', x2);
  el.setAttribute('y1', py);
  el.setAttribute('y2', py);
}
function draw() {
  status();
  const warmth = makeCurve(points);
  let path = '';
  for (let i = 0; i <= 1440; i += 6) path += (i ? 'L' : 'M') + i + ' ' + y(warmth(i)).toFixed(2);
  const t = currentMinutes();
  const previewK = drag?.changed ? (drag.pair ? drag.pair[0].k : drag.p.k) : warmth(t);
  tint(previewK);
  persist();
  const els = ensureGraph();
  if (els) {
    els.fill.setAttribute('d', path + 'V100H0Z');
    els.now.setAttribute('d', 'M' + t + ' 0v100');
    els.stroke.setAttribute('d', path);
    if (drag?.pair) {
      const [p1, p2] = drag.pair;
      const py = y(p1.k).toFixed(2);
      if (p2.t > p1.t) {
        setHiLine(els.hi1, p1.t, p2.t, py, true);
        setHiLine(els.hi2, 0, 0, py, false);
      } else {
        setHiLine(els.hi1, p1.t, 1440, py, true);
        setHiLine(els.hi2, 0, p2.t, py, true);
      }
    } else {
      setHiLine(els.hi1, 0, 0, 0, false);
      setHiLine(els.hi2, 0, 0, 0, false);
    }
  }
  for (const b of document.querySelectorAll('.dot')) {
    const p = b.point;
    b.style.left = x(p.t) + '%';
    b.style.top = y(p.k) + '%';
    b.setAttribute('aria-label', clock(p.t) + ' ' + roundK(p.k) + 'K ' + nameOf(p.k));
  }
  if (drag?.pair) {
    const py = y(drag.pair[0].k) + '%';
    const label = '↕ ' + roundK(drag.pair[0].k) + 'K';
    for (const el of document.querySelectorAll('.plateau.active')) {
      el.style.top = py;
      if (el.firstChild) el.firstChild.textContent = label;
    }
  } else {
    updatePlateaus();
  }
}
function show(p) {
  tip.hidden = false;
  tip.textContent = clock(p.t) + ' · ' + roundK(p.k) + 'K';
  tip.style.left = clamp(x(p.t), 12, 88) + '%';
}
function showPlateau(p1, p2) {
  tip.hidden = false;
  tip.textContent = clock(p1.t) + '–' + clock(p2.t) + ' · ' + roundK(p1.k) + 'K';
  tip.style.left = '50%';
}
function updatePlateaus() {
  for (const el of document.querySelectorAll('.plateau')) el.remove();
  if (points.length < 2) return;
  const n = points.length;
  for (let i = 0; i < n; i++) {
    const j = (i + 1) % n;
    const p1 = points[i],
      p2 = points[j];
    if (Math.abs(p1.k - p2.k) > 150) continue;
    const py = y((p1.k + p2.k) / 2);
    const wraps = p2.t < p1.t;
    const chunks = wraps
      ? [
          { l: x(p1.t), w: 100 - x(p1.t) },
          { l: 0, w: x(p2.t) },
        ]
      : [{ l: x(p1.t), w: x(p2.t) - x(p1.t) }];
    const active = drag?.pair?.[0] === p1 && drag?.pair?.[1] === p2;
    chunks.forEach((ch, ci) => {
      if (ch.w < 5) return;
      const hit = document.createElement('div');
      hit.className = 'plateau' + (active ? ' active' : '');
      hit.style.left = ch.l + 1.5 + '%';
      hit.style.width = Math.max(0, ch.w - 3) + '%';
      hit.style.top = py + '%';
      if (ci === 0 || ch.w > 18) {
        const pill = document.createElement('span');
        pill.textContent = '↕ ' + roundK(p1.k) + 'K';
        hit.append(pill);
      }
      hit.onpointerdown = (e) => {
        if (e.button !== 0 || drag || !enabled) return;
        e.preventDefault();
        plot.setPointerCapture(e.pointerId);
        hit.classList.toggle('active', true);
        drag = {
          pair: [p1, p2],
          id: e.pointerId,
          y: e.clientY,
          k1: p1.k,
          k2: p2.k,
          k: (p1.k + p2.k) / 2,
        };
        showPlateau(p1, p2);
        draw();
      };
      hit.onpointercancel = cancelDrag;
      hit.onpointerup = endDrag;
      id('marks').append(hit);
    });
  }
}
function rebuild() {
  points.sort((a, b) => a.t - b.t);
  tip.hidden = true;
  id('marks').innerHTML =
    Array.from(
      { length: 9 },
      (_, i) =>
        '<span class="tick ' +
        (i % 2 ? 'odd' : '') +
        '" style="left:' +
        i * 12.5 +
        '%">' +
        (i === 8 ? '24:00' : clock(i * 180)) +
        '</span>',
    ).join('') +
    '<span class="level" style="top:0">Cool</span><span class="level" style="top:56%">Warm</span><span class="level redLabel" title="Darkroom" style="top:100%">Red</span>';
  for (const p of points) {
    const b = document.createElement('button');
    b.className = 'dot';
    b.point = p;
    b.onpointerenter = () => {
      if (!drag) show(p);
    };
    b.onpointerleave = b.onblur = () => {
      if (!drag) tip.hidden = true;
    };
    b.onfocus = () => show(p);
    b.oncontextmenu = (e) => {
      e.preventDefault();
      remove(p);
    };
    b.onpointerdown = (e) => {
      if (e.button !== 0 || drag) return;
      e.preventDefault();
      plot.setPointerCapture(e.pointerId);
      drag = { p, id: e.pointerId, x: e.clientX, y: e.clientY, t: p.t, k: p.k };
      show(p);
    };
    b.onpointercancel = cancelDrag;
    b.onpointerup = endDrag;
    b.onkeydown = (e) => {
      if (['Delete', 'Backspace'].includes(e.key)) {
        e.preventDefault();
        remove(p);
        return;
      }
      if (!e.key.startsWith('Arrow')) return;
      e.preventDefault();
      if (!e.repeat) save();
      move(
        p,
        p.t + (e.key === 'ArrowLeft' ? -5 : e.key === 'ArrowRight' ? 5 : 0),
        p.k + (e.key === 'ArrowUp' ? 50 : e.key === 'ArrowDown' ? -50 : 0),
      );
    };
    id('marks').append(b);
  }
  draw();
}
function move(p, t, k) {
  const i = points.indexOf(p);
  const lo = i ? points[i - 1].t + 1 : 0,
    hi = i < points.length - 1 ? points[i + 1].t - 1 : 1439;
  p.t = clamp(t, lo, hi);
  p.k = clamp(k, 1200, 6500);
  draw();
  show(p);
}
function endDrag(e) {
  if (drag?.id !== e.pointerId) return;
  plot.onpointermove(e);
  drag = null;
  tip.hidden = true;
  draw();
}
function cancelDrag() {
  if (!drag) return;
  if (drag.changed) {
    if (drag.pair) {
      drag.pair[0].k = drag.k1;
      drag.pair[1].k = drag.k2;
    } else {
      Object.assign(drag.p, { t: drag.t, k: drag.k });
    }
    historyStack.pop();
  }
  drag = null;
  tip.hidden = true;
  draw();
}
plot.onpointerup = endDrag;
plot.onpointercancel = cancelDrag;
plot.onlostpointercapture = cancelDrag;
plot.onpointermove = (e) => {
  if (!drag || drag.id !== e.pointerId) return;
  if (drag.pair) {
    const dy = e.clientY - drag.y;
    if (!drag.changed) {
      if (!dy) return;
      save();
      drag.changed = true;
    }
    const nextK = clamp(drag.k - (5300 * dy) / plot.clientHeight, 1200, 6500);
    drag.pair[0].k = nextK;
    drag.pair[1].k = nextK;
    draw();
    showPlateau(drag.pair[0], drag.pair[1]);
    return;
  }
  const dx = e.clientX - drag.x,
    dy = e.clientY - drag.y;
  if (!drag.changed) {
    if (!dx && !dy) return;
    save();
    drag.changed = true;
  }
  move(drag.p, drag.t + (1440 * dx) / plot.clientWidth, drag.k - (5300 * dy) / plot.clientHeight);
};
plot.ondblclick = (e) => {
  if (e.button !== 0 || e.target.closest('.dot')) return;
  if (points.length === 12) return notify('12 point limit');
  const r = plot.getBoundingClientRect(),
    t = clamp(((e.clientX - r.left) * 1440) / r.width, 0, 1439),
    k = clamp(6500 - (5300 * (e.clientY - r.top)) / r.height, 1200, 6500);
  if (points.some((q) => Math.abs(q.t - t) < 1)) return notify('Time already used');
  save();
  points.push({ t, k });
  rebuild();
};
function save() {
  clearReset('resetSchedule');
  future.length = 0;
  historyStack.push(structuredClone(points));
  if (historyStack.length > 60) historyStack.shift();
  id('notice').hidden = true;
}
function travel(redo) {
  if (drag) return;
  const from = redo ? future : historyStack,
    to = redo ? historyStack : future;
  if (!from.length) return;
  clearReset('resetSchedule');
  to.push(points);
  points = from.pop();
  id('notice').hidden = true;
  rebuild();
}
function notify(text) {
  id('notice').hidden = false;
  $('#notice span').textContent = text;
  clearTimeout(timeout);
  timeout = setTimeout(() => (id('notice').hidden = true), 5000);
}
function remove(p) {
  if (points.length === 1) return notify('Keep one point');
  save();
  points = points.filter((q) => q !== p);
  rebuild();
  notify('Point removed');
}

document.onkeydown = (e) => {
  if (id('panel').hidden) return;
  if (!menu.hidden) {
    if (e.key === 'Escape') {
      e.preventDefault();
      hideMenu();
      power.focus();
    }
    return;
  }
  if (e.key === 'Escape') {
    if (drag) {
      cancelDrag();
      return;
    }
    if (pendingReset) {
      cancelReset();
      return;
    }
    if (id('home').hidden) settings(false);
    else dismiss();
    return;
  }
  if (!e.ctrlKey || e.altKey || id('home').hidden) return;
  const key = e.key.toLowerCase();
  if (key === 'z' || key === 'y') {
    e.preventDefault();
    travel(key === 'y' || e.shiftKey);
  }
};
let autostartLoaded = false;
function settings(open) {
  advanced(false);
  cancelReset();
  id('notice').hidden = true;
  id('home').hidden = open;
  id('prefs').hidden = !open;
  id(open ? 'back' : 'settings').focus({ preventScroll: true });
  if (open && native && !autostartLoaded) {
    autostartLoaded = true;
    invoke('get_autostart')
      .then((on) => setSwitch('startup', on))
      .catch(() => {
        id('startup').disabled = true;
      });
  }
}
async function dismiss() {
  cancelReset();
  if (!native) {
    window.close();
    return;
  }
  await finishSlider();
  await output.flush();
  try {
    await invoke('close_panel');
  } catch {
    notify('Could not close panel');
  }
}
click('settings', () => settings(true));
click('back', () => settings(false));
click('dismiss', dismiss);
click('closePrefs', dismiss);
function advanced(on) {
  id('advanced').hidden = !on;
  $('.columns').hidden = on;
  id('more').textContent = on ? 'General' : 'More';
  cancelReset();
}
click('more', () => advanced(id('advanced').hidden));
click('startup', async () => {
  const b = id('startup');
  b.disabled = true;
  try {
    setSwitch('startup', await invoke('set_autostart', { on: !b.classList.contains('on') }));
  } catch {
    notify('Startup change failed');
  } finally {
    b.disabled = false;
  }
});
click('keep', () => {
  keep = !keep;
  setSwitch('keep', keep);
  persist();
});
click('closeTray', () => {
  closeTray = !closeTray;
  setSwitch('closeTray', closeTray);
  persist();
});
click('updates', () => {
  updates = !updates;
  setSwitch('updates', updates);
  store('updateOnStart', updates);
});
let update;
async function checkUpdates(automatic = false) {
  const b = id('check');
  if (b.disabled) return;
  b.disabled = true;
  try {
    if (update && !automatic) {
      b.textContent = 'Installing…';
      await update.downloadAndInstall();
      await relaunch();
      return;
    }
    b.textContent = 'Checking…';
    update = await check();
    b.textContent = update ? 'Install version ' + update.version : 'Check for updates';
    id('settings').classList.toggle('available', !!update);
    if (!automatic && !update) notify('Up to date');
  } catch {
    b.textContent = update ? 'Retry update' : 'Check for updates';
    if (!automatic) notify('Update unavailable');
  } finally {
    b.disabled = false;
  }
}
click('check', () => checkUpdates());

const confirmWindowMs = 2500;
let pendingReset = null,
  confirmTimer,
  deadline;
const restores = new Map();
function clearReset(key) {
  const button = id(key);
  restores.delete(key);
  button.textContent = button.dataset.original;
  delete button.dataset.phase;
}
function cancelReset() {
  clearTimeout(confirmTimer);
  if (pendingReset) clearReset(pendingReset);
  pendingReset = null;
}
for (const key of ['resetSchedule', 'resetColours']) {
  const button = id(key),
    isSchedule = key === 'resetSchedule';
  button.dataset.original = button.textContent;
  button.onkeydown = (e) => {
    if (e.repeat && e.key === 'Enter') e.preventDefault();
  };
  button.onclick = () => {
    if (pendingReset !== key || Date.now() >= deadline) {
      cancelReset();
      if (restores.has(key)) {
        const restore = restores.get(key);
        clearReset(key);
        restore();
        return;
      }
      pendingReset = key;
      deadline = Date.now() + confirmWindowMs;
      button.dataset.phase = 'confirm';
      button.textContent = 'Confirm';
      confirmTimer = setTimeout(cancelReset, confirmWindowMs);
      return;
    }
    cancelReset();
    if (isSchedule) {
      save();
      points = schedule();
      rebuild();
      restores.set(key, () => travel(false));
    } else {
      const brightness = id('brightness').value;
      id('brightness').value = 100;
      id('brightness').oninput();
      draw();
      restores.set(key, () => {
        id('brightness').value = brightness;
        id('brightness').oninput();
        draw();
      });
    }
    button.dataset.phase = 'undo';
    button.textContent = isSchedule ? '↶ Undo schedule reset' : '↶ Undo brightness reset';
  };
}
const power = id('power'),
  pauseBtn = id('pauseBtn'),
  menu = id('snooze'),
  hours = id('hours');
let resumeAt = 0,
  resumeTimer;
function hideMenu() {
  menu.hidden = true;
  power.setAttribute('aria-expanded', 'false');
  pauseBtn?.setAttribute('aria-expanded', 'false');
}
function openMenu(trigger, focusFirst) {
  if (!menu.hidden) return hideMenu();
  hours.value = '';
  hours.setCustomValidity('');
  menu.hidden = false;
  trigger.setAttribute('aria-expanded', 'true');
  if (focusFirst) menu.querySelector('button')?.focus();
}
function setPower(on, end = 0, silent = false) {
  hideMenu();
  enabled = on;
  resumeAt = end;
  clearInterval(resumeTimer);
  resumeTimer = end ? setInterval(checkResume, 1000) : null;
  id('until').hidden = !end;
  if (end) {
    const d = new Date(end),
      now = new Date();
    const day =
      d.toDateString() === now.toDateString()
        ? ''
        : d.toLocaleDateString('en-AU', { day: 'numeric', month: 'short' }) + ' ';
    id('until').textContent = 'Off until ' + day + clock(currentMinutes(d));
    id('until').title = d.toLocaleString();
  }
  if (!silent) draw();
}
click('power', () => setPower(!enabled));
if (pauseBtn) pauseBtn.onclick = () => openMenu(pauseBtn, false);
power.oncontextmenu = (e) => {
  e.preventDefault();
  openMenu(power, e.button !== 2);
};
document.addEventListener(
  'pointerdown',
  (e) => {
    if (!menu.contains(e.target) && !power.contains(e.target) && !pauseBtn?.contains(e.target)) hideMenu();
  },
  true,
);
document.addEventListener('focusin', (e) => {
  if (!menu.contains(e.target) && e.target !== power && e.target !== pauseBtn) hideMenu();
});
function turnOff(h) {
  const end = Date.now() + Math.round(h * 3600000);
  if (!(h > 0) || !Number.isFinite(new Date(end).getTime()) || end <= Date.now()) {
    hours.setCustomValidity('Enter a positive number of hours.');
    hours.reportValidity();
    return;
  }
  setPower(false, end);
  power.focus();
}
for (const b of menu.querySelectorAll('[data-hours]')) b.onclick = () => turnOff(+b.dataset.hours);
hours.oninput = () => hours.setCustomValidity('');
menu.onsubmit = (e) => {
  e.preventDefault();
  turnOff(Number(hours.value.trim().replace(',', '.')));
};
function checkResume() {
  if (resumeAt && Date.now() >= resumeAt) setPower(true);
}
document.addEventListener('visibilitychange', checkResume);
window.addEventListener('focus', checkResume);
function syncBrightnessUi() {
  const b = id('brightness');
  b.style.setProperty('--pct', (b.value - 20) * 1.25 + '%');
  id('percent').textContent = b.title = b.value + '%';
}
id('brightness').oninput = (e) => {
  clearReset('resetColours');
  syncBrightnessUi();
  if (e) {
    sliding = true;
    clearTimeout(slideTimeout);
    slideTimeout = setTimeout(finishSlider, 2000);
  }
  draw();
};
id('brightness').onchange = finishSlider;
window.addEventListener('blur', () => {
  cancelDrag();
  finishSlider();
});

function followTray({ enabled: on, pauseUntil }) {
  const end = pauseUntil > Date.now() ? pauseUntil : 0;
  setPower(!!on && !end, end);
}
async function boot() {
  // The app's schedule.json (which the tray menu also changes) is the saved
  // copy; localStorage only stands in for it in the browser build.
  let from = read;
  if (native) {
    try {
      const saved = await invoke('get_schedule');
      if (saved) {
        from = (key, fallback) => saved[key] ?? read(key, fallback);
        points = loadCurve(from);
        enabled = !!from('enabled', true);
        keep = !!from('keepOnClose', false);
        closeTray = !!from('closeToTray', true);
      }
    } catch {}
  }
  setSwitch('keep', keep);
  setSwitch('updates', updates);
  setSwitch('closeTray', closeTray);
  id('brightness').value = clamp(Number(from('brightness', 100)) || 100, 20, 100);
  const end = Number(from('pauseUntil', 0));
  const paused = Number.isFinite(new Date(end).getTime()) && end > Date.now();
  if (paused) {
    enabled = false;
    resumeAt = end;
  }
  setPower(enabled, resumeAt, true);
  syncBrightnessUi();
  rebuild();
  if (native) {
    listen('schedule-tick', () => {
      checkResume();
      if (!drag) draw();
    });
    listen('gamma-status', (e) => output.status(e.payload));
    listen('schedule-changed', (e) => followTray(e.payload));
    if (updates) setTimeout(() => checkUpdates(true), 4000);
  } else {
    for (const key of ['startup', 'closeTray', 'more', 'dismiss', 'closePrefs']) id(key).hidden = true;
    setInterval(() => {
      if (!drag) draw();
    }, 10000);
  }
}
boot();
