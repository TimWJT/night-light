import './startup.js';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getVersion } from '@tauri-apps/api/app';
import { check as checkUpdate } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';

const IS_NATIVE = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
const STORAGE_PREFIX = 'nightlight.';

const DEFAULTS = {
  theme: 'auto',
  width: 'normal',
  font: 'sans',
  outline: 'off',
  enabled: true,
  mode: 'schedule',       // 'schedule' (your curve) | 'manual'
  manualK: 3400,
  brightness: 100,
  stepSize: 200,
  textSize: 16,
  previewTint: !IS_NATIVE,
  keepOnClose: false,
  closeToTray: true,
  updateOnStart: true,
  effect: 'normal',       // 'normal' | 'movie' | 'darkroom' | 'grayscale'
  movieUntil: 0,          // timestamp ms, 0 = no active movie timer
  pauseUntil: 0,          // timestamp ms, 0 = not paused
  pauseMode: null,        // null | '1h' | 'sunrise' (until the curve's morning)
};

// Curve shapes for the fade into a point; schedule.rs knows the same four.
const EASES = ['smooth', 'linear', 'easeIn', 'easeOut'];
const EASE_NAMES = { smooth: 'Smooth', linear: 'Straight', easeIn: 'Slow start', easeOut: 'Fast start' };
const MAX_POINTS = 12;

const PRESETS = [
  { id: 'recommended', name: 'Recommended Colors', dayK: 6500, sunsetK: 3400, nightK: 2300, tag: '6500 / 3400 / 2300K' },
  { id: 'eyestrain',   name: 'Reduce Eyestrain',   dayK: 5500, sunsetK: 3200, nightK: 2100, tag: '5500 / 3200 / 2100K' },
  { id: 'coding',      name: 'Late Night Coding',  dayK: 6000, sunsetK: 3000, nightK: 1900, tag: '6000 / 3000 / 1900K' },
  { id: 'working',     name: 'Working Late',       dayK: 6500, sunsetK: 4200, nightK: 2700, tag: '6500 / 4200 / 2700K' },
  { id: 'reading',     name: 'Warm Paper Reading', dayK: 5000, sunsetK: 3100, nightK: 2200, tag: '5000 / 3100 / 2200K' },
  { id: 'cave',        name: 'Cave Painting',      dayK: 4500, sunsetK: 2700, nightK: 1600, tag: '4500 / 2700 / 1600K' },
  { id: 'ember',       name: 'Ember Bedtime',      dayK: 5000, sunsetK: 2400, nightK: 1200, tag: '5000 / 2400 / 1200K' },
];

const EFFECTS = [
  { id: 'normal',    name: 'Normal Spectrum',            tag: 'Planckian' },
  { id: 'movie',     name: 'Movie Mode (4200K)',         tag: 'Cinema 2.5h' },
  { id: 'darkroom',  name: 'Darkroom Red',               tag: 'Red LUT' },
  { id: 'grayscale', name: 'E-Ink Grayscale (Window)',   tag: 'Window Mono' },
];

const QUICK_TEMPS = [
  { kelvin: 6500, name: 'Daylight',       tag: '6500K' },
  { kelvin: 5000, name: 'Morning Sun',    tag: '5000K' },
  { kelvin: 4200, name: 'Fluorescent',    tag: '4200K' },
  { kelvin: 3400, name: 'Halogen Lamp',   tag: '3400K' },
  { kelvin: 2700, name: 'Incandescent',   tag: '2700K' },
  { kelvin: 2300, name: 'Warm Dimmed',    tag: '2300K' },
  { kelvin: 1900, name: 'Candlelight',    tag: '1900K' },
  { kelvin: 1200, name: 'Campfire Ember', tag: '1200K' },
];

function loadSaved(key, fallback) {
  try {
    const raw = localStorage.getItem(STORAGE_PREFIX + key);
    if (raw === null) return fallback;
    const parsed = JSON.parse(raw);
    return parsed ?? fallback;
  } catch {
    return fallback;
  }
}

function saveValue(key, value) {
  try {
    localStorage.setItem(STORAGE_PREFIX + key, JSON.stringify(value));
  } catch { /* ignore storage errors */ }
}

const state = {
  theme: loadSaved('theme', DEFAULTS.theme),
  width: loadSaved('width', DEFAULTS.width),
  font: loadSaved('font', DEFAULTS.font),
  outline: loadSaved('outline', DEFAULTS.outline),
  enabled: Boolean(loadSaved('enabled', DEFAULTS.enabled)),
  mode: loadSaved('mode', DEFAULTS.mode) === 'manual' ? 'manual' : 'schedule',
  points: null, // filled in by loadPoints() below
  selectedPoint: 0,
  manualK: clampNum(loadSaved('manualK', DEFAULTS.manualK), 1200, 6500, DEFAULTS.manualK),
  brightness: clampNum(loadSaved('brightness', DEFAULTS.brightness), 20, 100, DEFAULTS.brightness),
  stepSize: clampNum(loadSaved('stepSize', DEFAULTS.stepSize), 50, 500, DEFAULTS.stepSize),
  textSize: clampNum(loadSaved('textSize', DEFAULTS.textSize), 13, 22, DEFAULTS.textSize),
  previewTint: Boolean(loadSaved('previewTint', DEFAULTS.previewTint)),
  keepOnClose: Boolean(loadSaved('keepOnClose', DEFAULTS.keepOnClose)),
  closeToTray: Boolean(loadSaved('closeToTray', DEFAULTS.closeToTray)),
  updateOnStart: Boolean(loadSaved('updateOnStart', DEFAULTS.updateOnStart)),
  effect: ['normal', 'movie', 'darkroom', 'grayscale'].includes(loadSaved('effect', DEFAULTS.effect))
    ? loadSaved('effect', DEFAULTS.effect)
    : DEFAULTS.effect,
  movieUntil: Number(loadSaved('movieUntil', 0)) || 0,
  pauseUntil: Number(loadSaved('pauseUntil', 0)) || 0,
  pauseMode: loadSaved('pauseMode', null),
  previewing: false,
  previewMinutes: null,
  displays: ['Primary Display (256-entry LUT)'],
  hardwareActive: IS_NATIVE,
  hardwareResult: null,
};

function clampNum(val, min, max, fallback) {
  const n = Number(val);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, n));
}

/** Saved curve, or one built from the 1.3.0 sunset settings (day / sunset / night warmth and wake time). */
function loadPoints() {
  const saved = loadSaved('points', null);
  if (Array.isArray(saved) && saved.length) return normalizePoints(saved);
  return makePoints(
    clampNum(loadSaved('dayK', 6500), 1200, 6500, 6500),
    clampNum(loadSaved('sunsetK', 3400), 1200, 6500, 3400),
    clampNum(loadSaved('nightK', 2300), 1200, 6500, 2300),
    Math.round(clampNum(loadSaved('wakeTime', 7), 4, 11, 7) * 60),
  );
}
state.points = loadPoints();

function savePoints() {
  // normalizePoints makes new objects, so keep the selection by its time.
  const selT = state.points[state.selectedPoint]?.t;
  state.points = normalizePoints(state.points);
  const sel = state.points.findIndex(p => p.t === selT);
  if (sel >= 0) state.selectedPoint = sel;
  saveValue('points', state.points);
}

/**
 * Planckian blackbody locus approximation (1000K - 10000K) -> normalized RGB [0..1].
 * Derived from CIE 1964 10-degree color matching / Tanner Helland curve,
 * anchored so 6500K is exact neutral white (1, 1, 1).
 */
function kelvinToRgb(kelvin) {
  const k = clampNum(kelvin, 1000, 10000, 6500);
  if (k >= 6500) {
    return { r: 1, g: 1, b: 1 };
  }
  const t = k / 100;
  const r = 1.0;

  // Compute raw value at t and at t65=65 so we normalize smoothly to 1.0 at 6500K
  const rawG = (99.4708025861 * Math.log(t) - 161.1195681661) / 255;
  const maxG = (99.4708025861 * Math.log(65) - 161.1195681661) / 255;
  const g = Math.min(1, Math.max(0, rawG / maxG));

  let b = 0;
  if (t > 19) {
    const rawB = (138.5177312231 * Math.log(t - 10) - 305.0447927307) / 255;
    const maxB = (138.5177312231 * Math.log(55) - 305.0447927307) / 255;
    b = Math.min(1, Math.max(0, rawB / maxB));
  }

  return { r, g, b };
}

/**
 * Builds the 3x256 16-bit gamma ramp lookup table (0..65535) for Win32 SetDeviceGammaRamp.
 */
function buildGammaRamp(kelvin, brightness = 100, effect = 'normal') {
  const dim = clampNum(brightness, 20, 100, 100) / 100;
  const base = effect === 'darkroom'
    ? { r: 1, g: 0, b: 0 }
    : kelvinToRgb(effect === 'movie' ? 4200 : kelvin);

  const rLut = new Array(256);
  const gLut = new Array(256);
  const bLut = new Array(256);

  for (let i = 0; i < 256; i++) {
    const linear = i / 255;
    rLut[i] = Math.round(linear * base.r * dim * 65535);
    gLut[i] = Math.round(linear * base.g * dim * 65535);
    bLut[i] = Math.round(linear * base.b * dim * 65535);
  }
  return { r: rLut, g: gLut, b: bLut, multipliers: { r: base.r * dim, g: base.g * dim, b: base.b * dim } };
}

function wrapDay(m) {
  return ((m % 1440) + 1440) % 1440;
}

/** The starter curve: daytime at wake, evening warmth at 19:30, bedtime 8 hours before wake. */
function makePoints(dayK = 6500, eveK = 3400, nightK = 2300, wakeMin = 420) {
  return normalizePoints([
    { t: wakeMin, k: dayK, fade: 30, ease: 'smooth' },
    { t: 1170, k: eveK, fade: 60, ease: 'smooth' },
    { t: wrapDay(wakeMin - 480), k: nightK, fade: 45, ease: 'smooth' },
  ]);
}

/** Cleans a saved or edited curve: whole minutes, one point per minute, sorted. schedule.rs mirrors this. */
function normalizePoints(raw) {
  const out = [];
  for (const p of Array.isArray(raw) ? raw : []) {
    if (!p || !Number.isFinite(Number(p.t)) || !Number.isFinite(Number(p.k))) continue;
    const t = wrapDay(Math.round(Number(p.t)));
    if (out.some(o => o.t === t)) continue;
    out.push({
      t,
      k: Math.round(clampNum(p.k, 1200, 6500, 3400)),
      fade: Math.round(clampNum(p.fade, 0, 720, 30)),
      ease: EASES.includes(p.ease) ? p.ease : 'smooth',
    });
    if (out.length === MAX_POINTS) break;
  }
  out.sort((a, b) => a.t - b.t);
  return out.length ? out : makePoints();
}

function easeValue(ease, u) {
  const x = Math.min(1, Math.max(0, u));
  if (ease === 'linear') return x;
  if (ease === 'easeIn') return x * x;
  if (ease === 'easeOut') return 1 - (1 - x) * (1 - x);
  return 0.5 - 0.5 * Math.cos(Math.PI * x);
}

/**
 * The curve at a minute of the day. Each point is where the display arrives at
 * its warmth; it holds the previous point's warmth until `fade` minutes before,
 * then bends along `ease`. Fade 0 is an instant step.
 */
function curveAt(minutes, points = state.points) {
  const n = points.length;
  if (!n) return { kelvin: 6500, prevIndex: -1, nextIndex: -1, fading: false };
  if (n === 1) return { kelvin: points[0].k, prevIndex: 0, nextIndex: 0, fading: false };
  const m = wrapDay(minutes);
  let p = n - 1;
  for (let i = 0; i < n; i++) {
    if (points[i].t <= m) p = i; else break;
  }
  const q = (p + 1) % n;
  const prev = points[p];
  const next = points[q];
  const span = wrapDay(next.t - prev.t) || 1440;
  const elapsed = wrapDay(m - prev.t);
  const fade = Math.min(next.fade, span);
  const start = span - fade;
  if (fade > 0 && elapsed > start) {
    const u = (elapsed - start) / fade;
    return {
      kelvin: Math.round(prev.k + (next.k - prev.k) * easeValue(next.ease, u)),
      prevIndex: p,
      nextIndex: q,
      fading: prev.k !== next.k,
    };
  }
  return { kelvin: prev.k, prevIndex: p, nextIndex: q, fading: false };
}

/** Minutes between a point and the one before it (the most its fade can use). */
function gapBefore(index, points = state.points) {
  const n = points.length;
  if (n < 2) return 1440;
  const prev = points[(index - 1 + n) % n];
  return wrapDay(points[index].t - prev.t) || 1440;
}

/** When the fade into a point starts, after clamping to the gap before it. */
function fadeStartOf(index, points = state.points) {
  const p = points[index];
  return wrapDay(p.t - Math.min(p.fade, gapBefore(index, points)));
}

/** The next point (from `minutes`) whose warmth differs from the one before it. */
function nextChange(minutes, points = state.points) {
  const n = points.length;
  if (n < 2) return null;
  const { nextIndex } = curveAt(minutes, points);
  for (let step = 0; step < n; step++) {
    const i = (nextIndex + step) % n;
    const prev = points[(i - 1 + n) % n];
    if (points[i].k !== prev.k) return { index: i, point: points[i], prevK: prev.k, start: fadeStartOf(i, points) };
  }
  return null;
}

function phaseName(at, points = state.points) {
  if (!at.fading) return 'Steady';
  return points[at.nextIndex].k < points[at.prevIndex].k ? 'Getting warmer' : 'Getting cooler';
}

function describeKelvin(kelvin, effect = 'normal') {
  if (effect === 'darkroom') return 'Darkroom Red Monochrome';
  if (effect === 'grayscale') return 'E-Ink Grayscale (Window Preview)';
  if (effect === 'movie') return 'Cinema Warmth (Shadow-Safe)';
  if (kelvin >= 6200) return 'Daylight (Neutral D65)';
  if (kelvin >= 5000) return 'Cool Morning Sunlight';
  if (kelvin >= 4000) return 'Fluorescent / Office Light';
  if (kelvin >= 3200) return 'Warm White / Halogen';
  if (kelvin >= 2500) return 'Soft Incandescent Bulb';
  if (kelvin >= 1800) return 'Candlelight Warmth';
  return 'Deep Campfire Ember';
}

function formatMinutes(min) {
  const m = ((Math.round(min) % 1440) + 1440) % 1440;
  const hh = String(Math.floor(m / 60)).padStart(2, '0');
  const mm = String(m % 60).padStart(2, '0');
  return `${hh}:${mm}`;
}

function currentMinutes(now = new Date()) {
  return now.getHours() * 60 + now.getMinutes();
}

/* ---------- DOM helpers ---------- */
const $ = sel => document.querySelector(sel);

let toastTimer = 0;
function toast(message) {
  const el = $('#toast');
  if (!el) return;
  el.textContent = message;
  el.classList.add('on');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('on'), 2100);
}

function applyTheme(value, announce = true) {
  const theme = window.__nightLightTheme ? window.__nightLightTheme.apply(value) : (value === 'light' || value === 'dark' ? value : 'auto');
  state.theme = theme;
  saveValue('theme', theme);
  const btn = $('#btn-theme');
  if (btn) {
    btn.setAttribute('aria-pressed', String(theme !== 'auto'));
    btn.title = `Theme: ${theme} (t)`;
  }
  if (announce) toast(`Theme: ${theme}`);
}

function cycleTheme() {
  const order = ['auto', 'light', 'dark'];
  const next = order[(order.indexOf(state.theme) + 1) % order.length];
  applyTheme(next, true);
}

function applyWidth(value, announce = true) {
  const width = ['normal', 'wide', 'full'].includes(value) ? value : 'normal';
  state.width = width;
  document.documentElement.setAttribute('data-width', width);
  saveValue('width', width);
  const btn = $('#btn-width');
  if (btn) {
    btn.setAttribute('aria-pressed', String(width !== 'normal'));
    btn.title = `Width: ${width} (w)`;
  }
  if (announce) toast(`Width: ${width}`);
}

function cycleWidth() {
  const order = ['normal', 'wide', 'full'];
  const next = order[(order.indexOf(state.width) + 1) % order.length];
  applyWidth(next, true);
}

function applyFont(value, announce = true) {
  const font = value === 'serif' ? 'serif' : 'sans';
  state.font = font;
  document.documentElement.setAttribute('data-font', font);
  saveValue('font', font);
  const btn = $('#btn-font');
  if (btn) {
    btn.setAttribute('aria-pressed', String(font === 'serif'));
    btn.title = `Font: ${font} (f)`;
  }
  if (announce) toast(`Font: ${font}`);
}

function toggleFont() {
  applyFont(state.font === 'serif' ? 'sans' : 'serif', true);
}

function toggleOutline(force) {
  const next = typeof force === 'boolean' ? (force ? 'on' : 'off') : (state.outline === 'on' ? 'off' : 'on');
  state.outline = next;
  document.documentElement.setAttribute('data-outline', next);
  saveValue('outline', next);
  const btn = $('#btn-outline');
  if (btn) btn.setAttribute('aria-pressed', String(next === 'on'));
}

function clearPauseAndEnable() {
  state.enabled = true;
  state.pauseUntil = 0;
  state.pauseMode = null;
  saveValue('enabled', true);
  saveValue('pauseUntil', 0);
  saveValue('pauseMode', null);
}

async function syncCloseToTray(on) {
  if (!IS_NATIVE) return true;
  try {
    await invoke('set_close_to_tray', { on: Boolean(on) });
    return true;
  } catch {
    toast('Could not update the close button setting');
    return false;
  }
}

// Whether Night Light starts at sign-in lives in Windows, not localStorage.
let autostartOn = false;

async function setAutostart(on) {
  try {
    autostartOn = Boolean(await invoke('set_autostart', { on: Boolean(on) }));
  } catch {
    toast('Could not change Start with Windows');
  }
  const box = $('#cfg-autostart');
  if (box) box.checked = autostartOn;
}

async function syncKeepOnClose(keep) {
  if (!IS_NATIVE) return true;
  try {
    await invoke('set_keep_gamma_on_exit', { keep: Boolean(keep) });
    return true;
  } catch {
    toast('Could not update exit gamma setting');
    return false;
  }
}

function applyEffect(effectId, announce = true, { preserveTimer = false, refresh = true } = {}) {
  let valid = ['normal', 'movie', 'darkroom', 'grayscale'].includes(effectId) ? effectId : 'normal';
  // Restoring saved state (preserveTimer) never starts a new movie: a timer
  // that ran out while the window was closed ends Movie Mode instead.
  if (valid === 'movie' && preserveTimer && !(state.movieUntil > Date.now())) valid = 'normal';
  state.effect = valid;
  if (valid === 'movie') {
    if (!preserveTimer) {
      state.movieUntil = Date.now() + 2.5 * 3600 * 1000;
      saveValue('movieUntil', state.movieUntil);
    }
  } else if (state.movieUntil !== 0) {
    state.movieUntil = 0;
    saveValue('movieUntil', 0);
  }
  document.documentElement.setAttribute('data-effect', valid);
  saveValue('effect', valid);
  const btn = $('#btn-effect');
  if (btn) {
    btn.setAttribute('aria-pressed', String(valid !== 'normal'));
    btn.title = `Color effect: ${valid} (e)`;
  }
  if (refresh) {
    renderSidebar();
    refreshOutput();
  }
  if (announce) toast(`Effect: ${valid}`);
}

function cycleEffect() {
  const order = ['normal', 'movie', 'darkroom', 'grayscale'];
  const next = order[(order.indexOf(state.effect) + 1) % order.length];
  applyEffect(next, true);
}

/** A preset keeps your times and shape and swaps the warmth: coolest points get its day warmth, warmest its night warmth, the rest its evening warmth. */
function presetPoints(preset, points = state.points) {
  const ks = points.map(p => p.k);
  const hi = Math.max(...ks);
  const lo = Math.min(...ks);
  return points.map(p => ({ ...p, k: p.k === hi ? preset.dayK : p.k === lo ? preset.nightK : preset.sunsetK }));
}

function selectPreset(presetId, announce = true) {
  const preset = PRESETS.find(p => p.id === presetId);
  if (!preset) return;
  state.points = presetPoints(preset);
  state.mode = 'schedule';
  clearPauseAndEnable();
  if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
  savePoints();
  saveValue('mode', state.mode);
  syncControlsFromState();
  renderSidebar();
  refreshOutput();
  if (announce) toast(`Preset: ${preset.name}`);
}

function setQuickTemp(kelvin, announce = true) {
  const k = clampNum(kelvin, 1200, 6500, 3400);
  state.manualK = k;
  state.mode = 'manual';
  clearPauseAndEnable();
  if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
  saveValue('manualK', k);
  saveValue('mode', 'manual');
  syncControlsFromState();
  renderSidebar();
  refreshOutput();
  if (announce) toast(`Manual warmth: ${k}K`);
}

/**
 * +/- in Manual changes the held warmth. On the curve it changes the point
 * that sets the current warmth: the one being faded into, or (while steady)
 * the one held now plus any following points at the same warmth.
 */
function stepKelvin(direction) {
  const delta = direction * state.stepSize;
  let appliedK;
  if (state.mode === 'manual') {
    appliedK = clampNum(state.manualK + delta, 1200, 6500, 3400);
    state.manualK = appliedK;
    saveValue('manualK', appliedK);
  } else {
    const pts = state.points;
    const at = curveAt(currentMinutes(), pts);
    const n = pts.length;
    const first = at.fading ? at.nextIndex : at.prevIndex;
    const oldK = pts[first].k;
    appliedK = clampNum(oldK + delta, 1200, 6500, 3400);
    for (let step = 0, i = first; step < n && pts[i].k === oldK; step++, i = (i + 1) % n) {
      pts[i].k = appliedK;
      if (at.fading) break;
    }
    state.selectedPoint = first;
    savePoints();
  }
  clearPauseAndEnable();
  if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
  syncControlsFromState();
  renderSidebar();
  refreshOutput();
  toast(`${appliedK}K`);
}

/** Before an explicit power or pause action: drop a drag in progress (it would
 * otherwise commit on release and undo the pause), end any preview, and stop
 * holding the schedule for a slider so the action is saved at once. */
function endEditingForAction() {
  cancelCurveDrag();
  stop24hPreview();
  releaseScheduleHold(false);
}

function togglePower(force) {
  endEditingForAction();
  const currentlyPaused = !state.enabled || (state.pauseUntil > Date.now());
  const next = typeof force === 'boolean' ? force : currentlyPaused;
  state.enabled = next;
  if (next) {
    clearPauseAndEnable();
  } else {
    state.pauseUntil = 0;
    state.pauseMode = null;
    saveValue('enabled', false);
    saveValue('pauseUntil', 0);
    saveValue('pauseMode', null);
  }
  refreshOutput();
  toast(state.enabled ? 'Night Light enabled' : 'Paused (6500K neutral)');
}

function pauseForOneHour() {
  endEditingForAction();
  if (state.pauseMode === '1h' && state.pauseUntil > Date.now()) {
    clearPauseAndEnable();
    refreshOutput();
    toast('Resumed schedule');
    return;
  }
  state.enabled = true;
  state.pauseUntil = Date.now() + 3600 * 1000;
  state.pauseMode = '1h';
  saveValue('enabled', true);
  saveValue('pauseUntil', state.pauseUntil);
  saveValue('pauseMode', '1h');
  refreshOutput();
  toast('Paused for 1 hour');
}

/**
 * When "morning" is on your curve: the next time it finishes rising to its
 * coolest warmth. A flat curve falls back to 07:00.
 */
function nextMorning(now = new Date(), points = state.points) {
  const hi = Math.max(...points.map(p => p.k));
  const n = points.length;
  const rises = points.filter((p, i) => p.k === hi && points[(i - 1 + n) % n].k < hi).map(p => p.t);
  const times = rises.length ? rises : [420];
  // Built as local clock times (not "now + minutes"), so a daylight-saving
  // change overnight still lands on the curve's morning time.
  let best = null;
  for (const day of [0, 1, 2]) {
    for (const t of times) {
      const c = new Date(now.getFullYear(), now.getMonth(), now.getDate() + day, Math.floor(t / 60), t % 60, 0, 0);
      if (c.getTime() > now.getTime() && (!best || c < best)) best = c;
    }
    if (best) break;
  }
  return best;
}

function pauseUntilSunrise() {
  endEditingForAction();
  if (state.pauseMode === 'sunrise' && state.pauseUntil > Date.now()) {
    clearPauseAndEnable();
    refreshOutput();
    toast('Resumed schedule');
    return;
  }
  const target = nextMorning();
  state.enabled = true;
  state.pauseUntil = target.getTime();
  state.pauseMode = 'sunrise';
  saveValue('enabled', true);
  saveValue('pauseUntil', state.pauseUntil);
  saveValue('pauseMode', 'sunrise');
  refreshOutput();
  toast(`Paused until morning (${formatMinutes(target.getHours() * 60 + target.getMinutes())})`);
}

/**
 * Evaluates the current effective Kelvin, phase name and where we are on the curve.
 */
function evaluateCurrentOutput(now = new Date()) {
  if (state.pauseUntil > 0 && Date.now() >= state.pauseUntil) {
    state.pauseUntil = 0;
    state.pauseMode = null;
    saveValue('pauseUntil', 0);
    saveValue('pauseMode', null);
  }

  if (state.effect === 'movie' && state.movieUntil > 0 && Date.now() >= state.movieUntil) {
    state.effect = 'normal';
    state.movieUntil = 0;
    saveValue('effect', 'normal');
    saveValue('movieUntil', 0);
    document.documentElement.setAttribute('data-effect', 'normal');
    const btn = $('#btn-effect');
    if (btn) {
      btn.setAttribute('aria-pressed', 'false');
      btn.title = 'Color effect: normal (e)';
    }
    renderSidebar();
  }

  const mins = state.previewing && state.previewMinutes !== null
    ? state.previewMinutes
    : currentMinutes(now);
  const at = curveAt(mins);
  const base = { at, minutes: mins, isPaused: false, brightness: state.brightness };

  const isPaused = !state.enabled || (state.pauseUntil > Date.now());
  if (isPaused && !state.previewing) {
    return {
      ...base,
      kelvin: 6500,
      brightness: 100,
      phase: state.pauseMode === '1h' ? 'Paused (1h)' : state.pauseMode === 'sunrise' ? 'Paused until morning' : 'Paused',
      isPaused: true,
    };
  }
  if (state.effect === 'movie' && !state.previewing) {
    return { ...base, kelvin: 4200, phase: 'Movie Mode' };
  }
  if (state.mode === 'manual' && !state.previewing) {
    return { ...base, kelvin: state.manualK, phase: 'Manual Hold' };
  }
  const phase = phaseName(at);
  return { ...base, kelvin: at.kelvin, phase: state.previewing ? `Preview · ${phase}` : phase };
}

function kelvinSwatchCss(kelvin) {
  const rgb = kelvinToRgb(kelvin);
  const r = Math.round(rgb.r * 255);
  const g = Math.round(rgb.g * 255);
  const b = Math.round(rgb.b * 255);
  return `rgb(${r}, ${g}, ${b})`;
}

// The native controller drops any write whose seq is below the last one it saw,
// and it outlives the page: after a webview reload (F5 / Ctrl+R) a counter that
// restarted at 0 would be refused forever. Seeding from the clock keeps every
// page load's sequence above the previous one's (stays a safe integer).
let gammaSeq = Date.now() * 1000;
let gammaInFlight = false;
let pendingGammaReq = null;
let lastAppliedKey = '';
let activeGammaKey = '';
// Seq and key of the request behind state.hardwareResult, so a late
// `gamma-status` event from the native reassert loop can't overwrite a newer result.
let hardwareSeq = 0;
// Seq of the newest command sent to the native side, answered or not. A
// status event older than it describes a screen that command is changing.
let dispatchedSeq = 0;

/**
 * Identifies a hardware request. Pause (restore) and "apply 6500K at 100%"
 * look the same on screen but are different commands: only an apply keeps
 * the native side re-asserting the ramp, so they must never share a key.
 */
function gammaKey(isPaused, kelvin, brightness, effect) {
  return isPaused ? 'restore' : `apply:${kelvin}:${brightness}:${effect}`;
}
let hardwareKey = '';

function formatDriverStatus() {
  if (!IS_NATIVE) return 'Browser Planckian Color-Matrix Preview';
  if (!state.hardwareActive) return 'Software Tint Fallback (GDI Restricted)';
  const res = state.hardwareResult;
  if (res && res.displaysTotal > 0 && res.displaysUpdated < res.displaysTotal) {
    return `Win32 GDI SetDeviceGammaRamp (Partial ${res.displaysUpdated}/${res.displaysTotal})`;
  }
  if (res && typeof res.strength === 'number' && res.strength < 0.995) {
    return `Win32 GDI SetDeviceGammaRamp (GDI Range Limited · ${Math.round(res.strength * 100)}%)`;
  }
  return 'Win32 GDI SetDeviceGammaRamp (Hardware LUT)';
}

function applyChannelReadout(r, g, b, brightness) {
  const rPct = Math.round(r * 100);
  const gPct = Math.round(g * 100);
  const bPct = Math.round(b * 100);

  const metaEl = $('#docmeta');
  if (metaEl) metaEl.textContent = `${brightness}% · R ${rPct}% G ${gPct}% B ${bPct}%`;
  const rgbEl = $('#channel-rgb');
  if (rgbEl) rgbEl.textContent = `R ${r.toFixed(3)} · G ${g.toFixed(3)} · B ${b.toFixed(3)}`;

  const barR = $('#bar-r');
  const barG = $('#bar-g');
  const barB = $('#bar-b');
  const pctR = $('#pct-r');
  const pctG = $('#pct-g');
  const pctB = $('#pct-b');
  if (barR) barR.style.width = `${rPct}%`;
  if (barG) barG.style.width = `${gPct}%`;
  if (barB) barB.style.width = `${bPct}%`;
  if (pctR) pctR.textContent = `${rPct}%`;
  if (pctG) pctG.textContent = `${gPct}%`;
  if (pctB) pctB.textContent = `${bPct}%`;
}

function updateHardwareStatusDom() {
  const driverEl = $('#driver-status');
  if (driverEl) driverEl.textContent = formatDriverStatus();
  const out = evaluateCurrentOutput();
  const effMode = out.isPaused || state.previewing ? 'normal' : state.effect;
  updateWindowPreviewTint(out.kelvin, out.brightness, effMode, out.isPaused);
  const res = state.hardwareResult;
  if (IS_NATIVE && state.hardwareActive && res && Array.isArray(res.multipliers) && res.multipliers.length === 3) {
    applyChannelReadout(res.multipliers[0], res.multipliers[1], res.multipliers[2], out.brightness);
  }
}

async function drainGammaQueue() {
  if (gammaInFlight) return;
  gammaInFlight = true;
  try {
    while (pendingGammaReq) {
      const req = pendingGammaReq;
      pendingGammaReq = null;
      if (req.key === lastAppliedKey) continue;
      const seq = ++gammaSeq;
      dispatchedSeq = seq;
      // A different command is about to change the screen: the old success no
      // longer describes it. Only this request's own success sets it again.
      lastAppliedKey = '';
      try {
        const res = req.isPaused
          ? await invoke('restore_display_gamma', { seq })
          : await invoke('apply_display_gamma', {
              kelvin: req.effKelvin,
              brightness: req.effBrightness,
              effect: req.effMode,
              seq,
            });
        if (res && res.stale) continue;
        hardwareSeq = seq;
        hardwareKey = req.key;
        if (res && typeof res.applied === 'boolean') {
          state.hardwareActive = res.applied;
          state.hardwareResult = res;
          if (res.applied) {
            lastAppliedKey = req.key;
          }
        } else {
          lastAppliedKey = req.key;
        }
        updateHardwareStatusDom();
      } catch {
        state.hardwareActive = false;
        state.hardwareResult = null;
        updateHardwareStatusDom();
      }
    }
  } finally {
    gammaInFlight = false;
  }
}

/**
 * The native side re-checks the displays every 5 s and sends `gamma-status`
 * only when that changes how many show the warmth (a display that failed came
 * back after sleep, or a monitor was plugged in). Keeps the status line honest
 * without waiting for the next colour change.
 */
async function refreshDisplayList() {
  if (!IS_NATIVE) return;
  try {
    const displays = await invoke('list_displays');
    if (Array.isArray(displays) && displays.length > 0) {
      state.displays = displays;
      const dispEl = $('#display-list');
      if (dispEl) dispEl.textContent = state.displays.join(', ');
    }
  } catch { /* ignore */ }
}

function handleGammaStatus(payload) {
  if (!IS_NATIVE || !payload || typeof payload.seq !== 'number') return;
  const res = payload.result;
  if (!res || typeof res.applied !== 'boolean') return;
  // A newer command was sent (even if its reply hasn't come back yet): this
  // event is about an older one and must not touch the cache or the status.
  if (payload.seq < Math.max(hardwareSeq, dispatchedSeq)) return;
  const prevTotal = state.hardwareResult?.displaysTotal;
  state.hardwareActive = res.applied;
  state.hardwareResult = res;
  // An apply that reached no display isn't recorded as applied (so it is retried);
  // once the native side has warmed a display for it, it counts as applied.
  if (res.applied && payload.seq === hardwareSeq && hardwareKey) lastAppliedKey = hardwareKey;
  if (typeof res.displaysTotal === 'number' && (res.displaysTotal !== prevTotal || res.displaysTotal !== state.displays.length)) {
    refreshDisplayList();
  }
  updateHardwareStatusDom();
}

function pushGammaToHardware(kelvin, brightness, effect, isPaused) {
  // The native command takes `kelvin: u32`; a fractional value would fail to deserialize.
  const effKelvin = isPaused ? 6500 : Math.round(kelvin);
  const effBrightness = isPaused ? 100 : brightness;
  const effMode = isPaused ? 'normal' : effect;
  const key = gammaKey(isPaused, effKelvin, effBrightness, effMode);
  activeGammaKey = key;

  if (!IS_NATIVE) return Promise.resolve();
  if (key === lastAppliedKey && !pendingGammaReq && !gammaInFlight) return Promise.resolve();

  pendingGammaReq = { effKelvin, effBrightness, effMode, isPaused, key };
  return drainGammaQueue();
}

/**
 * Sends the schedule settings to the native side whenever they change. When
 * Night Light closes to the tray the webview is destroyed and Rust carries on
 * the schedule from these (schedule.rs mirrors evaluateCurrentOutput).
 */
let lastPushedSchedule = '';
// While a point or fade handle is held, or a slider is mid-move, the schedule
// is not saved to the native side; it is saved once when you let go.
let curveDragging = false;
let scheduleHold = false;
// Set by bindEvents: ends a curve drag without saving it (puts the points back).
let cancelCurveDrag = () => {};
// A slider holds the schedule from its first 'input' until 'change' (release),
// window blur, or 2 s without input, so a schedule tick between two inputs
// doesn't save the half-way value either.
let scheduleHoldTimer = 0;
function releaseScheduleHold(push = true) {
  clearTimeout(scheduleHoldTimer);
  scheduleHoldTimer = 0;
  if (!scheduleHold) return;
  scheduleHold = false;
  if (push) pushScheduleToNative();
}
const withScheduleHeld = fn => e => {
  scheduleHold = true;
  clearTimeout(scheduleHoldTimer);
  scheduleHoldTimer = setTimeout(() => releaseScheduleHold(), 2000);
  fn(e);
};
function pushScheduleToNative() {
  if (!IS_NATIVE || curveDragging || scheduleHold) return;
  const config = {
    enabled: state.enabled,
    mode: state.mode,
    points: state.points,
    manualK: state.manualK,
    brightness: state.brightness,
    effect: state.effect,
    movieUntil: state.movieUntil,
    pauseUntil: state.pauseUntil,
    keepOnClose: state.keepOnClose,
    closeToTray: state.closeToTray,
  };
  const json = JSON.stringify(config);
  if (json === lastPushedSchedule) return;
  lastPushedSchedule = json;
  invoke('set_schedule', { config }).catch(() => { lastPushedSchedule = ''; });
}

function updateWindowPreviewTint(kelvin, brightness, effect, isPaused) {
  const root = document.documentElement;
  const useOverlay = state.previewTint || (IS_NATIVE && !state.hardwareActive);
  if (!useOverlay || isPaused || effect === 'darkroom') {
    root.style.setProperty('--tint-alpha', '0');
    root.style.setProperty('--dim-alpha', '0');
    return;
  }
  const rgb = kelvinToRgb(effect === 'movie' ? 4200 : kelvin);
  const r = Math.round(rgb.r * 255);
  const g = Math.round(rgb.g * 255);
  const b = Math.round(rgb.b * 255);
  // Warmth intensity scales smoothly from 0 at 6500K up to 0.34 at 1200K
  const warmthStrength = Math.max(0, Math.min(0.36, ((6500 - kelvin) / (6500 - 1200)) * 0.32));
  const dimAlpha = Math.max(0, Math.min(0.72, (100 - brightness) / 115));

  root.style.setProperty('--tint-r', String(r));
  root.style.setProperty('--tint-g', String(g));
  root.style.setProperty('--tint-b', String(b));
  root.style.setProperty('--tint-alpha', warmthStrength.toFixed(3));
  root.style.setProperty('--dim-alpha', dimAlpha.toFixed(3));
}

/* ---------- curve graph & point editor ---------- */
const CURVE_W = 640;
const CURVE_H = 168;
const CURVE_TOP = 18;
const CURVE_BOT = 138;
const kToY = k => CURVE_BOT - ((clampNum(k, 1200, 6500, 3400) - 1200) / (6500 - 1200)) * (CURVE_BOT - CURVE_TOP);
const yToK = y => 1200 + ((CURVE_BOT - y) / (CURVE_BOT - CURVE_TOP)) * (6500 - 1200);
const mToX = m => (clampNum(m, 0, 1440, 0) / 1440) * CURVE_W;

function curvePath(from, to, step = 5) {
  const parts = [];
  const add = m => parts.push(`${parts.length ? 'L' : 'M'}${mToX(m).toFixed(1)},${kToY(curveAt(m).kelvin).toFixed(1)}`);
  for (let m = from; m < to; m += step) add(m);
  add(to);
  return parts.join(' ');
}

/** The selected point's fade, drawn thicker. Fades that cross midnight are drawn in two pieces. */
function selectedFadePath() {
  const i = state.selectedPoint;
  const p = state.points[i];
  if (!p || state.points.length < 2) return '';
  const start = fadeStartOf(i);
  if (start === p.t) return '';
  if (start < p.t) return curvePath(start, p.t, 2);
  return `${curvePath(start, 1440, 2)} ${curvePath(0, p.t, 2)}`;
}

function setHandlePos(el, minutes, kelvin) {
  el.style.left = `${(mToX(minutes) / CURVE_W) * 100}%`;
  el.style.top = `${(kToY(kelvin) / CURVE_H) * 100}%`;
}

function renderCurve(evalOut) {
  const { minutes, kelvin } = evalOut;
  const lineD = curvePath(0, 1440);
  $('#curve-line')?.setAttribute('d', lineD);
  $('#curve-area')?.setAttribute('d', `${lineD} L${CURVE_W},146 L0,146 Z`);
  $('#curve-sel')?.setAttribute('d', selectedFadePath());

  // Point handles: reuse the elements so a drag or focus survives a redraw.
  const layer = $('#curve-handles');
  if (layer && typeof document.createElement === 'function') {
    const pts = state.points;
    let handles = [...layer.querySelectorAll('.curve-pt')];
    while (handles.length < pts.length) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'curve-pt';
      layer.appendChild(b);
      handles.push(b);
    }
    while (handles.length > pts.length) handles.pop().remove();
    pts.forEach((p, i) => {
      const b = handles[i];
      b.dataset.index = String(i);
      setHandlePos(b, p.t, p.k);
      b.style.background = kelvinSwatchCss(p.k);
      b.classList.toggle('selected', i === state.selectedPoint);
      b.setAttribute('aria-label', `Point ${i + 1}: ${p.k}K at ${formatMinutes(p.t)}. Arrows move it, Delete removes it`);
    });
    let fadeEl = layer.querySelector('.curve-fade');
    if (!fadeEl) {
      fadeEl = document.createElement('span');
      fadeEl.className = 'curve-fade';
      fadeEl.title = 'Drag to change when the fade starts';
      layer.appendChild(fadeEl);
    }
    const sel = pts[state.selectedPoint];
    const start = sel ? fadeStartOf(state.selectedPoint) : 0;
    const showFade = sel && pts.length > 1 && start !== sel.t;
    fadeEl.hidden = !showFade;
    if (showFade) setHandlePos(fadeEl, start, curveAt(start).kelvin);

    let nowEl = layer.querySelector('.curve-now');
    if (!nowEl) {
      nowEl = document.createElement('span');
      nowEl.className = 'curve-now';
      layer.appendChild(nowEl);
    }
    setHandlePos(nowEl, minutes, kelvin);
    nowEl.style.background = kelvinSwatchCss(kelvin);
  }

  const curX = mToX(minutes).toFixed(1);
  const cursor = $('#curve-cursor');
  if (cursor) {
    cursor.setAttribute('x1', curX);
    cursor.setAttribute('x2', curX);
  }

  const timeLabel = $('#curve-time-label');
  if (timeLabel) {
    timeLabel.innerHTML = `${state.previewing ? 'Preview time' : 'Now'}: <b>${formatMinutes(minutes)}</b> (${kelvin}K)`;
  }
  const curveWrap = $('#curve-container');
  if (curveWrap) {
    curveWrap.setAttribute('aria-valuenow', String(Math.round(minutes)));
    curveWrap.setAttribute('aria-valuetext', `${formatMinutes(minutes)} (${kelvin}K)`);
  }
  renderPointEditor();
}

function renderPointEditor() {
  const pts = state.points;
  state.selectedPoint = Math.min(Math.max(0, state.selectedPoint), pts.length - 1);
  const i = state.selectedPoint;
  const p = pts[i];
  if (!p) return;
  const n = pts.length;
  const prev = pts[(i - 1 + n) % n];
  const start = fadeStartOf(i);
  const fade = wrapDay(p.t - start);
  const setText = (sel, text) => { const el = $(sel); if (el) el.textContent = text; };

  setText('#pe-title', `Point ${i + 1} of ${n}`);
  let summary;
  if (n === 1) summary = `${p.k}K all day. Add a point to make it change.`;
  else if (prev.k === p.k) summary = `Stays at ${p.k}K through ${formatMinutes(p.t)}`;
  else if (fade === 0) summary = `Jumps from ${prev.k}K to ${p.k}K at ${formatMinutes(p.t)}`;
  else summary = `${prev.k}K → ${p.k}K, from ${formatMinutes(start)} to ${formatMinutes(p.t)} (${fade} min)`;
  setText('#pe-summary', summary);

  const timeEl = $('#pe-time');
  if (timeEl && document.activeElement !== timeEl) timeEl.value = formatMinutes(p.t);
  const startEl = $('#pe-start');
  if (startEl && document.activeElement !== startEl) startEl.value = formatMinutes(start);
  if (startEl) startEl.disabled = n < 2;
  const kEl = $('#pe-k');
  if (kEl) kEl.value = String(p.k);
  setText('#pe-k-val', `${p.k}K`);
  setText('#pe-k-desc', describeKelvin(p.k).split(' ')[0]);
  const sw = $('#pe-swatch');
  if (sw) sw.style.background = kelvinSwatchCss(p.k);

  const easeSeg = $('#pe-ease');
  if (easeSeg) {
    for (const btn of easeSeg.querySelectorAll('button')) {
      const val = btn.dataset.val;
      btn.setAttribute('aria-checked', String(val === 'instant' ? p.fade === 0 : p.fade > 0 && val === p.ease));
      btn.disabled = n < 2;
    }
  }
  const del = $('#pe-delete');
  if (del) del.disabled = n < 2;
  const add = $('#pe-add');
  if (add) add.disabled = n >= MAX_POINTS;
}

/** Any edit to the curve puts you back on it (out of Manual, pauses and effects) and saves it. */
function curveEdited({ select } = {}) {
  if (select) state.selectedPoint = Math.max(0, state.points.indexOf(select));
  savePoints();
  state.mode = 'schedule';
  saveValue('mode', 'schedule');
  clearPauseAndEnable();
  if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
  syncControlsFromState();
  renderSidebar();
  refreshOutput();
}

function addPointAt(minutes) {
  if (state.points.length >= MAX_POINTS) {
    toast(`Up to ${MAX_POINTS} points`);
    return;
  }
  const t = wrapDay(Math.round(minutes / 5) * 5);
  if (state.points.some(p => p.t === t)) {
    state.selectedPoint = state.points.findIndex(p => p.t === t);
    refreshOutput();
    return;
  }
  // Starts on the curve as it is, so nothing changes until you drag it.
  const k = Math.round(curveAt(t).kelvin / 50) * 50;
  const point = { t, k, fade: 30, ease: 'smooth' };
  state.points.push(point);
  curveEdited({ select: point });
  toast(`Added a point at ${formatMinutes(t)}. Drag it up or down to change the warmth`);
}

/** "Add point" button: the middle of the longest stretch without one. */
function addPointInLargestGap() {
  const pts = state.points;
  let best = 0;
  let bestGap = -1;
  pts.forEach((p, i) => {
    const g = gapBefore(i);
    if (g > bestGap) { bestGap = g; best = i; }
  });
  addPointAt(pts.length < 2 ? pts[0].t + 720 : pts[best].t - bestGap / 2);
}

function deleteSelectedPoint() {
  if (state.points.length < 2) return;
  const [gone] = state.points.splice(state.selectedPoint, 1);
  state.selectedPoint = Math.max(0, state.selectedPoint - 1);
  curveEdited();
  toast(`Removed the ${formatMinutes(gone.t)} point`);
}

/** Move the selected point; refuses a minute another point already uses. */
function moveSelectedPoint(t, k) {
  const p = state.points[state.selectedPoint];
  if (!p) return false;
  const nt = wrapDay(Math.round(t));
  if (nt !== p.t && state.points.some(o => o !== p && o.t === nt)) return false;
  p.t = nt;
  if (k !== undefined) p.k = Math.round(clampNum(k, 1200, 6500, p.k));
  state.points.sort((a, b) => a.t - b.t);
  state.selectedPoint = state.points.indexOf(p);
  return true;
}

function setSelectedFadeStart(startMin) {
  const i = state.selectedPoint;
  const p = state.points[i];
  if (!p) return;
  const gap = Math.min(gapBefore(i), 720);
  const d = wrapDay(p.t - Math.round(startMin));
  // Dragged past the point itself: snap to no fade rather than wrapping to the longest one.
  p.fade = d <= gap ? d : (1440 - d < d - gap ? 0 : gap);
}

function parseTimeInput(value) {
  const m = /^(\d{1,2}):(\d{2})/.exec(String(value || ''));
  if (!m) return null;
  return Number(m[1]) * 60 + Number(m[2]);
}

function refreshOutput() {
  const out = evaluateCurrentOutput();
  const effKelvin = out.isPaused ? 6500 : Math.round(out.kelvin);
  const effBrightness = out.isPaused ? 100 : out.brightness;
  // The 24h preview shows your curve, so active effects step aside.
  const effMode = out.isPaused || state.previewing ? 'normal' : state.effect;
  document.documentElement.setAttribute('data-effect', state.previewing ? effMode : state.effect);
  // Build from the effective values, so a paused display reads neutral even
  // while an effect such as Darkroom is still selected.
  const ramp = buildGammaRamp(effKelvin, effBrightness, effMode);
  const targetKey = gammaKey(out.isPaused, effKelvin, effBrightness, effMode);
  const hwMatch = IS_NATIVE && state.hardwareActive && state.hardwareResult
    && lastAppliedKey === targetKey
    && Array.isArray(state.hardwareResult.multipliers)
    && state.hardwareResult.multipliers.length === 3;
  const [r, g, b] = hwMatch
    ? state.hardwareResult.multipliers
    : [ramp.multipliers.r, ramp.multipliers.g, ramp.multipliers.b];

  // Top bar
  const powerBtn = $('#btn-power');
  const powerLabel = $('#power-label');
  const liveDot = $('#live');
  if (powerBtn) powerBtn.setAttribute('aria-pressed', String(!out.isPaused));
  if (powerLabel) powerLabel.textContent = out.isPaused ? 'Paused' : 'Active';
  if (liveDot) {
    liveDot.className = out.isPaused ? 'paused' : 'on';
    liveDot.title = out.isPaused ? 'Display warmth paused' : 'Display gamma controller active';
  }

  const titleEl = $('#title');
  if (titleEl) {
    titleEl.innerHTML = `<b>${out.phase}</b> &middot; ${out.kelvin}K`;
  }
  const zoomVal = $('#zoomval');
  if (zoomVal) {
    zoomVal.textContent = `${out.kelvin}K`;
  }

  // Hero card
  const swatch = $('#phase-swatch');
  if (swatch) swatch.style.background = kelvinSwatchCss(out.kelvin);
  const phaseName = $('#phase-name');
  if (phaseName) phaseName.textContent = out.phase;
  const heroKelvin = $('#hero-kelvin');
  if (heroKelvin) {
    heroKelvin.innerHTML = `${out.kelvin}K <span id="hero-desc">${describeKelvin(out.kelvin, effMode)}</span>`;
  }
  const heroSub = $('#hero-sub');
  const change = nextChange(out.minutes);
  if (heroSub) {
    if (out.isPaused) {
      heroSub.textContent = 'Display is at neutral 6500K daylight';
    } else if (state.effect === 'movie' && !state.previewing) {
      const remMins = state.movieUntil > Date.now() ? Math.max(1, Math.ceil((state.movieUntil - Date.now()) / 60000)) : 150;
      const hrs = Math.floor(remMins / 60);
      const mins = remMins % 60;
      heroSub.textContent = `Cinema warmth at 4200K · ${hrs}h ${mins}m remaining`;
    } else if (state.mode === 'manual') {
      heroSub.textContent = `Manual hold at ${out.kelvin}K · ${out.brightness}% brightness`;
    } else if (out.at.fading) {
      const target = state.points[out.at.nextIndex];
      heroSub.textContent = `Your curve · fading to ${target.k}K by ${formatMinutes(target.t)}`;
    } else if (change) {
      heroSub.textContent = `Your curve · next change starts at ${formatMinutes(change.start)}`;
    } else {
      heroSub.textContent = 'Your curve · the same warmth all day';
    }
  }

  const setText = (sel, text) => { const el = $(sel); if (el) el.textContent = text; };
  setText('#stat-next-time', change ? formatMinutes(change.start) : '—');
  setText('#stat-next-k', change ? `${change.point.k}K` : '—');
  setText('#stat-next-shape', change ? (change.point.fade === 0 ? 'Instant' : `${EASE_NAMES[change.point.ease]} · ${wrapDay(change.point.t - change.start)}m`) : '—');

  // Manual warmth & brightness
  setText('#val-manual', `${state.manualK}K`);
  setText('#desc-manual', describeKelvin(state.manualK).split(' ')[0]);
  const manualSwatch = $('#swatch-manual');
  if (manualSwatch) manualSwatch.style.background = kelvinSwatchCss(state.manualK);
  $('#card-manual')?.classList.toggle('active-phase', !out.isPaused && state.mode === 'manual');
  setText('#val-brightness', `${state.brightness}%`);
  setText('#desc-brightness', state.brightness === 100 ? 'Full output' : 'Dimmed');

  // Mode buttons
  const manualLabel = $('#manual-k-label');
  if (manualLabel) manualLabel.textContent = `${state.manualK}K`;
  const mSched = $('#mode-schedule');
  const mManual = $('#mode-manual');
  const mPause1h = $('#mode-pause-1h');
  const mPauseSr = $('#mode-pause-sunrise');
  const mMovie = $('#mode-movie');
  const mDark = $('#mode-darkroom');
  if (mSched) mSched.setAttribute('data-active', String(!out.isPaused && state.mode === 'schedule' && state.effect === 'normal'));
  if (mManual) mManual.setAttribute('data-active', String(!out.isPaused && state.mode === 'manual' && state.effect === 'normal'));
  if (mPause1h) mPause1h.setAttribute('data-active', String(out.isPaused && state.pauseMode === '1h'));
  if (mPauseSr) mPauseSr.setAttribute('data-active', String(out.isPaused && state.pauseMode === 'sunrise'));
  if (mMovie) mMovie.setAttribute('data-active', String(!out.isPaused && state.effect === 'movie'));
  if (mDark) mDark.setAttribute('data-active', String(!out.isPaused && state.effect === 'darkroom'));

  const btnPauseHour = $('#btn-pause-hour');
  if (btnPauseHour) btnPauseHour.setAttribute('aria-pressed', String(out.isPaused && state.pauseMode === '1h'));

  // Gamma panel
  const driverEl = $('#driver-status');
  if (driverEl) {
    driverEl.textContent = formatDriverStatus();
  }
  applyChannelReadout(r, g, b, out.brightness);
  const dispEl = $('#display-list');
  if (dispEl) {
    dispEl.textContent = state.displays.join(', ');
  }

  renderCurve(out);
  updateWindowPreviewTint(out.kelvin, out.brightness, effMode, out.isPaused);
  pushGammaToHardware(out.kelvin, out.brightness, effMode, out.isPaused);
  pushScheduleToNative();
}

function renderSidebar() {
  const presetList = $('#preset-list');
  if (presetList) {
    presetList.innerHTML = PRESETS.map(p => {
      const active = state.mode === 'schedule' && JSON.stringify(presetPoints(p)) === JSON.stringify(state.points);
      return `<a role="button" tabindex="0" data-preset="${p.id}" class="${active ? 'active' : ''}"><span>${p.name}</span><small>${p.tag}</small></a>`;
    }).join('');
  }

  const effectList = $('#effect-list');
  if (effectList) {
    effectList.innerHTML = EFFECTS.map(e => {
      const active = state.effect === e.id;
      return `<a role="button" tabindex="0" data-effect-item="${e.id}" class="${active ? 'active' : ''}"><span>${e.name}</span><small>${e.tag}</small></a>`;
    }).join('');
  }

  const quickList = $('#quick-temp-list');
  if (quickList) {
    quickList.innerHTML = QUICK_TEMPS.map(q => {
      const active = state.mode === 'manual' && state.manualK === q.kelvin;
      return `<a role="button" tabindex="0" data-quick-k="${q.kelvin}" class="${active ? 'active' : ''}"><span>${q.name}</span><small>${q.tag}</small></a>`;
    }).join('');
  }
}

function syncControlsFromState() {
  const sManual = $('#slider-manual');
  const sBri = $('#slider-brightness');
  if (sManual) sManual.value = String(state.manualK);
  if (sBri) sBri.value = String(state.brightness);

  const cfgStep = $('#cfg-step');
  const cfgStepVal = $('#cfg-step-val');
  if (cfgStep) cfgStep.value = String(state.stepSize);
  if (cfgStepVal) cfgStepVal.textContent = `${state.stepSize}K`;

  const cfgText = $('#cfg-textsize');
  const cfgTextVal = $('#cfg-textsize-val');
  if (cfgText) cfgText.value = String(state.textSize);
  if (cfgTextVal) cfgTextVal.textContent = `${state.textSize}px`;
  document.documentElement.style.setProperty('--base-size', `${state.textSize}px`);

  const cfgTint = $('#cfg-preview-tint');
  if (cfgTint) cfgTint.checked = state.previewTint;

  const cfgKeep = $('#cfg-restore-quit');
  if (cfgKeep) cfgKeep.checked = state.keepOnClose;
  const cfgTray = $('#cfg-close-to-tray');
  if (cfgTray) cfgTray.checked = state.closeToTray;
  const cfgAuto = $('#cfg-autostart');
  if (cfgAuto) cfgAuto.checked = autostartOn;

  const cfgUpdStart = $('#cfg-update-on-start');
  if (cfgUpdStart) cfgUpdStart.checked = state.updateOnStart;
  const cfgUpdHint = $('#cfg-update-hint');
  if (cfgUpdHint && !pendingUpdate && !checkingUpdates) {
    cfgUpdHint.textContent = state.updateOnStart
      ? 'Checked automatically when the app starts'
      : 'Automatic startup checks disabled';
  }

  const modeSeg = $('#cfg-mode');
  if (modeSeg) {
    for (const btn of modeSeg.querySelectorAll('button')) {
      btn.setAttribute('aria-checked', String(btn.dataset.val === state.mode));
    }
  }
}

let previewTimer = 0;
function start24hPreview() {
  if (previewTimer) {
    stop24hPreview();
    return;
  }
  // Playback owns the preview: a drag in progress is dropped, a scrub ends.
  cancelCurveDrag();
  state.previewing = true;
  state.previewMinutes = currentMinutes();
  const startMin = state.previewMinutes;
  let elapsedSteps = 0;
  const totalSteps = 96; // 15-min increments across 24 hours (~6.5 seconds)
  const btn = $('#btn-preview');
  if (btn) btn.setAttribute('aria-pressed', 'true');
  toast('Previewing your 24-hour curve…');

  previewTimer = setInterval(() => {
    elapsedSteps++;
    if (elapsedSteps >= totalSteps) {
      stop24hPreview();
      return;
    }
    state.previewMinutes = (startMin + elapsedSteps * 15) % 1440;
    refreshOutput();
  }, 65);
}

function stop24hPreview() {
  // Clear the timer first: something else (a drag) may already have turned
  // previewing off, and the interval must never outlive the preview.
  const hadTimer = previewTimer !== 0;
  if (hadTimer) clearInterval(previewTimer);
  previewTimer = 0;
  if (!state.previewing && !hadTimer) return;
  state.previewing = false;
  state.previewMinutes = null;
  const btn = $('#btn-preview');
  if (btn) btn.setAttribute('aria-pressed', 'false');
  refreshOutput();
}

function resetSettings() {
  Object.assign(state, {
    theme: DEFAULTS.theme,
    width: DEFAULTS.width,
    font: DEFAULTS.font,
    outline: DEFAULTS.outline,
    enabled: true,
    mode: DEFAULTS.mode,
    points: makePoints(),
    selectedPoint: 0,
    manualK: DEFAULTS.manualK,
    brightness: DEFAULTS.brightness,
    stepSize: DEFAULTS.stepSize,
    textSize: DEFAULTS.textSize,
    previewTint: DEFAULTS.previewTint,
    keepOnClose: DEFAULTS.keepOnClose,
    closeToTray: DEFAULTS.closeToTray,
    updateOnStart: DEFAULTS.updateOnStart,
    effect: DEFAULTS.effect,
    movieUntil: 0,
    pauseUntil: 0,
    pauseMode: null,
  });
  for (const key of Object.keys(DEFAULTS)) {
    saveValue(key, state[key]);
  }
  savePoints();
  syncKeepOnClose(DEFAULTS.keepOnClose);
  syncCloseToTray(DEFAULTS.closeToTray);
  applyTheme(state.theme, false);
  applyWidth(state.width, false);
  applyFont(state.font, false);
  toggleOutline(state.outline === 'on');
  applyEffect(state.effect, false, { refresh: false });
  syncControlsFromState();
  renderSidebar();
  refreshOutput();
  toast('Reset to defaults');
}

let lastFocusBeforeSettings = null;
function getSettingsFocusable() {
  const panel = $('#settings');
  if (!panel) return [];
  return [...panel.querySelectorAll('button, input, select, [tabindex]:not([tabindex="-1"])')]
    .filter(el => !el.disabled && el.offsetParent !== null);
}

function toggleSettings(force) {
  const panel = $('#settings');
  const btn = $('#btn-settings');
  if (!panel) return;
  const wasOpen = panel.classList.contains('on');
  const next = typeof force === 'boolean' ? force : !wasOpen;
  if (next === wasOpen) return;
  panel.classList.toggle('on', next);
  if (btn) btn.setAttribute('aria-pressed', String(next));
  if (next) {
    lastFocusBeforeSettings = document.activeElement || btn || null;
    const focusables = getSettingsFocusable();
    if (focusables.length > 0) focusables[0].focus();
  } else if (lastFocusBeforeSettings && typeof lastFocusBeforeSettings.focus === 'function') {
    if (panel.contains(document.activeElement)) {
      lastFocusBeforeSettings.focus();
    }
    lastFocusBeforeSettings = null;
  }
}

let pendingUpdate = null;
let checkingUpdates = false;
let installingUpdate = false;
async function checkForUpdates(manual = false) {
  if (!IS_NATIVE || checkingUpdates || installingUpdate) return;
  checkingUpdates = true;
  const btn = $('#cfg-check');
  const hint = $('#cfg-update-hint');
  if (btn) {
    btn.disabled = true;
    btn.textContent = 'Checking…';
  }
  if (hint) hint.textContent = 'Checking for updates…';

  try {
    const update = await checkUpdate();
    if (update) {
      pendingUpdate = update;
      if (hint) hint.textContent = `Update available: v${update.version}`;
      const banner = $('#update');
      const textEl = $('#update-text');
      if (textEl) textEl.textContent = `Night Light v${update.version} is available`;
      if (banner) banner.classList.add('on');
    } else {
      pendingUpdate = null;
      if (hint) hint.textContent = 'You are on the latest version';
      if (manual) toast('Night Light is up to date');
    }
  } catch {
    if (hint) hint.textContent = 'Update check unavailable';
    if (manual) toast('Could not check for updates');
  } finally {
    checkingUpdates = false;
    if (btn) {
      btn.disabled = false;
      btn.textContent = 'Check for updates';
    }
  }
}

function bindEvents() {
  const on = (sel, evt, fn) => {
    const el = $(sel);
    if (el) el.addEventListener(evt, fn);
  };

  const returnToSolar = () => {
    state.mode = 'schedule';
    clearPauseAndEnable();
    saveValue('mode', 'schedule');
    applyEffect('normal', false);
    syncControlsFromState();
    refreshOutput();
    toast('Following your curve');
  };

  on('#btn-power', 'click', () => togglePower());
  on('#btn-outline', 'click', () => toggleOutline());
  on('#btn-warmer', 'click', () => stepKelvin(-1));
  on('#btn-cooler', 'click', () => stepKelvin(1));
  on('#zoomval', 'click', returnToSolar);
  on('#zoomval', 'keydown', e => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      returnToSolar();
    }
  });
  on('#btn-preview', 'click', () => start24hPreview());
  on('#btn-pause-hour', 'click', () => pauseForOneHour());
  on('#btn-effect', 'click', () => cycleEffect());
  on('#btn-width', 'click', () => cycleWidth());
  on('#btn-font', 'click', () => toggleFont());
  on('#btn-theme', 'click', () => cycleTheme());
  on('#btn-settings', 'click', e => {
    e.stopPropagation();
    toggleSettings();
  });

  // Manual warmth & brightness sliders
  // Sliders change the screen live while moving; the schedule is saved to the
  // native side once, when the slider is released ('change').
  on('#slider-manual', 'input', withScheduleHeld(e => {
    state.manualK = clampNum(Number(e.target.value), 1200, 6500, DEFAULTS.manualK);
    state.mode = 'manual';
    saveValue('manualK', state.manualK);
    saveValue('mode', 'manual');
    clearPauseAndEnable();
    if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
    syncControlsFromState();
    renderSidebar();
    refreshOutput();
  }));
  on('#slider-brightness', 'input', withScheduleHeld(e => {
    state.brightness = Number(e.target.value);
    clearPauseAndEnable();
    saveValue('brightness', state.brightness);
    refreshOutput();
  }));
  on('#slider-manual', 'change', () => releaseScheduleHold());
  on('#slider-brightness', 'change', () => releaseScheduleHold());
  window.addEventListener('blur', () => releaseScheduleHold());

  // Quick mode cards
  on('#mode-schedule', 'click', returnToSolar);
  on('#mode-manual', 'click', () => {
    const out = evaluateCurrentOutput();
    state.manualK = clampNum(Math.round(out.kelvin / 50) * 50, 1200, 6500, DEFAULTS.manualK);
    state.mode = 'manual';
    clearPauseAndEnable();
    saveValue('manualK', state.manualK);
    saveValue('mode', 'manual');
    applyEffect('normal', false, { refresh: false });
    syncControlsFromState();
    renderSidebar();
    refreshOutput();
    toast(`Manual hold at ${state.manualK}K`);
  });
  on('#mode-pause-1h', 'click', () => pauseForOneHour());
  on('#mode-pause-sunrise', 'click', () => pauseUntilSunrise());
  on('#mode-movie', 'click', () => {
    clearPauseAndEnable();
    applyEffect(state.effect === 'movie' ? 'normal' : 'movie', true);
  });
  on('#mode-darkroom', 'click', () => {
    clearPauseAndEnable();
    applyEffect(state.effect === 'darkroom' ? 'normal' : 'darkroom', true);
  });

  // Curve graph: drag a point (time + warmth), drag the fade handle, click or
  // drag empty space to preview a time, double-click to add a point.
  const curveWrap = $('#curve-container');
  const plot = $('#curve-plot');
  if (curveWrap && plot) {
    let drag = null; // 'scrub' | 'point' | 'fade'
    let dragRaf = 0;
    let pending = null;
    // The curve as it was when a point or fade drag began, to tell a real
    // edit from a click and to put it back if the drag is cancelled.
    let before = null;
    // The pointer that started the drag (others are ignored) and whether it
    // has moved; a press and release without a move is a click.
    let dragPointer = null;
    let moved = false;
    const ownPointer = e => dragPointer === null || e?.pointerId === undefined || e.pointerId === dragPointer;
    const snapshot = () => ({ points: JSON.stringify(state.points), selectedPoint: state.selectedPoint });
    const toCurve = (clientX, clientY) => {
      const rect = plot.getBoundingClientRect();
      const rx = rect.width ? Math.min(1, Math.max(0, (clientX - rect.left) / rect.width)) : 0;
      const ry = rect.height ? Math.min(1, Math.max(0, (clientY - rect.top) / rect.height)) : 0;
      return { minutes: rx * 1440, kelvin: yToK(ry * CURVE_H) };
    };
    const applyDrag = ({ x, y }) => {
      const { minutes, kelvin } = toCurve(x, y);
      if (drag === 'scrub') {
        state.previewing = true;
        state.previewMinutes = Math.round(minutes) % 1440;
      } else if (drag === 'point') {
        moveSelectedPoint(Math.min(1435, Math.round(minutes / 5) * 5), Math.round(kelvin / 50) * 50);
        // Show the warmth being picked on the display while dragging.
        state.previewing = true;
        state.previewMinutes = state.points[state.selectedPoint].t;
      } else if (drag === 'fade') {
        setSelectedFadeStart(Math.round(minutes / 5) * 5);
      }
      refreshOutput();
    };
    /** Ends a drag. `commit` false (cancel, lost pointer, window blur) puts the curve back. */
    const endDrag = (commit = true, e = null) => {
      if (!drag) return;
      if (commit && moved) {
        // Where the pointer was let go is the final position; failing that, a
        // move still waiting for its animation frame.
        if (e && Number.isFinite(e.clientX) && Number.isFinite(e.clientY)) applyDrag({ x: e.clientX, y: e.clientY });
        else if (dragRaf && pending) applyDrag(pending);
      }
      if (dragRaf && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(dragRaf);
      dragRaf = 0;
      pending = null;
      const was = drag;
      const start = before;
      drag = null;
      before = null;
      dragPointer = null;
      moved = false;
      curveDragging = false;
      state.previewing = false;
      state.previewMinutes = null;
      if ((was === 'point' || was === 'fade') && start) {
        if (!commit) {
          state.points = JSON.parse(start.points);
          state.selectedPoint = start.selectedPoint;
          refreshOutput();
        } else if (JSON.stringify(state.points) !== start.points) {
          curveEdited();
        } else {
          // Just a click: selecting a point changes nothing else.
          refreshOutput();
        }
      } else {
        refreshOutput();
      }
    };
    cancelCurveDrag = () => endDrag(false);
    const capture = e => {
      try { curveWrap.setPointerCapture?.(e.pointerId); } catch { /* not capturable */ }
    };

    curveWrap.addEventListener('pointerdown', e => {
      if (e.button !== undefined && e.button !== 0) return;
      if (drag) {
        if (!ownPointer(e)) return; // a second pointer while one is dragging
        endDrag(true); // the same pointer again: its release was missed
      }
      stop24hPreview();
      dragPointer = e.pointerId ?? null;
      moved = false;
      const handle = e.target.closest?.('.curve-pt');
      if (handle) {
        e.preventDefault();
        state.selectedPoint = Number(handle.dataset.index) || 0;
        handle.focus?.();
        before = snapshot();
        drag = 'point';
        curveDragging = true;
        capture(e);
        refreshOutput();
        return;
      }
      if (e.target.closest?.('.curve-fade')) {
        e.preventDefault();
        before = snapshot();
        drag = 'fade';
        curveDragging = true;
        capture(e);
        return;
      }
      if (!e.target.closest?.('#curve-plot')) return;
      // No pointer capture here: it would retarget the double-click that adds a point.
      drag = 'scrub';
      applyDrag({ x: e.clientX, y: e.clientY });
    });
    window.addEventListener('pointermove', e => {
      if (!drag || !ownPointer(e)) return;
      moved = true;
      pending = { x: e.clientX, y: e.clientY };
      if (typeof requestAnimationFrame !== 'function') {
        applyDrag(pending);
        return;
      }
      if (!dragRaf) {
        dragRaf = requestAnimationFrame(() => {
          dragRaf = 0;
          if (drag && pending) applyDrag(pending);
        });
      }
    });
    window.addEventListener('pointerup', e => { if (ownPointer(e)) endDrag(true, e); });
    window.addEventListener('pointercancel', e => { if (ownPointer(e)) endDrag(false); });
    window.addEventListener('blur', () => endDrag(false));
    // Fires after pointerup too, when the drag has already ended (a no-op then).
    curveWrap.addEventListener('lostpointercapture', e => { if (ownPointer(e)) endDrag(false); });
    plot.addEventListener('dblclick', e => {
      if (e.target.closest?.('.curve-pt, .curve-fade')) return;
      addPointAt(toCurve(e.clientX, e.clientY).minutes);
    });

    curveWrap.addEventListener('keydown', e => {
      const handle = e.target.closest?.('.curve-pt');
      if (handle) {
        state.selectedPoint = Number(handle.dataset.index) || 0;
        const p = state.points[state.selectedPoint];
        const big = e.shiftKey;
        let moved = false;
        if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
          const dir = e.key === 'ArrowRight' ? 1 : -1;
          let t = p.t;
          // Step past any point in the way instead of getting stuck on it.
          for (let tries = 0; tries < 12 && !moved; tries++) {
            t = wrapDay(t + dir * (big ? 30 : 5));
            moved = moveSelectedPoint(t);
          }
        } else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
          moved = moveSelectedPoint(p.t, p.k + (e.key === 'ArrowUp' ? 1 : -1) * (big ? 250 : 50));
        } else if (e.key === 'Delete' || e.key === 'Backspace') {
          e.preventDefault();
          deleteSelectedPoint();
          $('#curve-handles .curve-pt.selected')?.focus?.();
          return;
        } else {
          return;
        }
        e.preventDefault();
        if (moved) curveEdited();
        $('#curve-handles .curve-pt.selected')?.focus?.();
        return;
      }
      if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        e.preventDefault();
        stop24hPreview();
        const base = state.previewing && state.previewMinutes !== null ? state.previewMinutes : currentMinutes();
        const delta = (e.key === 'ArrowRight' ? 1 : -1) * (e.shiftKey ? 60 : 15);
        state.previewing = true;
        state.previewMinutes = ((base + delta) % 1440 + 1440) % 1440;
        refreshOutput();
      } else if (e.key === 'Escape' && state.previewing) {
        state.previewing = false;
        state.previewMinutes = null;
        refreshOutput();
      }
    });
    curveWrap.addEventListener('focusout', e => {
      if (curveWrap.contains(e.relatedTarget)) return;
      if (!drag && state.previewing && !previewTimer) {
        state.previewing = false;
        state.previewMinutes = null;
        refreshOutput();
      }
    });
  }

  // Point editor
  on('#pe-prev', 'click', () => {
    state.selectedPoint = (state.selectedPoint - 1 + state.points.length) % state.points.length;
    refreshOutput();
  });
  on('#pe-next', 'click', () => {
    state.selectedPoint = (state.selectedPoint + 1) % state.points.length;
    refreshOutput();
  });
  on('#pe-time', 'change', e => {
    const t = parseTimeInput(e.target.value);
    if (t === null) return;
    const prev = JSON.stringify(state.points);
    if (!moveSelectedPoint(t)) {
      toast('Another point is already at that time');
      refreshOutput();
      return;
    }
    if (JSON.stringify(state.points) !== prev) curveEdited();
    else refreshOutput();
  });
  on('#pe-start', 'change', e => {
    const t = parseTimeInput(e.target.value);
    if (t === null) return;
    setSelectedFadeStart(t);
    curveEdited();
  });
  on('#pe-k', 'input', withScheduleHeld(e => {
    const p = state.points[state.selectedPoint];
    if (!p) return;
    p.k = clampNum(Number(e.target.value), 1200, 6500, p.k);
    curveEdited();
  }));
  on('#pe-k', 'change', () => releaseScheduleHold());
  on('#pe-ease', 'click', e => {
    const btn = e.target.closest('button[data-val]');
    const p = state.points[state.selectedPoint];
    if (!btn || !p) return;
    if (btn.dataset.val === 'instant') {
      p.fade = 0;
    } else {
      p.ease = btn.dataset.val;
      if (p.fade === 0) p.fade = Math.min(30, gapBefore(state.selectedPoint));
    }
    curveEdited();
  });
  on('#pe-add', 'click', () => addPointInLargestGap());
  on('#pe-delete', 'click', () => deleteSelectedPoint());
  on('#pe-reset', 'click', () => {
    state.points = makePoints();
    state.selectedPoint = 0;
    curveEdited();
    toast('Curve reset to the starter curve');
  });

  // Outline sidebar clicks & keyboard activation
  const activateSidebarTarget = target => {
    const presetItem = target.closest('[data-preset]');
    if (presetItem) {
      selectPreset(presetItem.dataset.preset, true);
      return true;
    }
    const effectItem = target.closest('[data-effect-item]');
    if (effectItem) {
      applyEffect(effectItem.dataset.effectItem, true);
      return true;
    }
    const quickItem = target.closest('[data-quick-k]');
    if (quickItem) {
      setQuickTemp(Number(quickItem.dataset.quickK), true);
      return true;
    }
    return false;
  };
  on('#outline', 'click', e => {
    activateSidebarTarget(e.target);
  });
  on('#outline', 'keydown', e => {
    if (e.key === 'Enter' || e.key === ' ') {
      if (activateSidebarTarget(e.target)) e.preventDefault();
    }
  });

  // Settings panel controls
  on('#cfg-mode', 'click', e => {
    const btn = e.target.closest('button[data-val]');
    if (!btn) return;
    state.mode = btn.dataset.val === 'manual' ? 'manual' : 'schedule';
    clearPauseAndEnable();
    if (state.effect !== 'normal') applyEffect('normal', false, { refresh: false });
    saveValue('mode', state.mode);
    syncControlsFromState();
    renderSidebar();
    refreshOutput();
  });
  on('#cfg-step', 'input', e => {
    state.stepSize = Number(e.target.value);
    saveValue('stepSize', state.stepSize);
    syncControlsFromState();
  });
  on('#cfg-textsize', 'input', e => {
    state.textSize = Number(e.target.value);
    saveValue('textSize', state.textSize);
    syncControlsFromState();
  });
  on('#cfg-preview-tint', 'change', e => {
    state.previewTint = Boolean(e.target.checked);
    saveValue('previewTint', state.previewTint);
    refreshOutput();
  });
  on('#cfg-restore-quit', 'change', async e => {
    const prev = state.keepOnClose;
    const next = Boolean(e.target.checked);
    state.keepOnClose = next;
    saveValue('keepOnClose', next);
    const ok = await syncKeepOnClose(next);
    if (!ok) {
      state.keepOnClose = prev;
      saveValue('keepOnClose', prev);
      e.target.checked = prev;
    }
    pushScheduleToNative();
  });
  on('#cfg-close-to-tray', 'change', async e => {
    const prev = state.closeToTray;
    const next = Boolean(e.target.checked);
    state.closeToTray = next;
    saveValue('closeToTray', next);
    if (!(await syncCloseToTray(next))) {
      state.closeToTray = prev;
      saveValue('closeToTray', prev);
      e.target.checked = prev;
    }
    pushScheduleToNative();
  });
  on('#cfg-autostart', 'change', e => setAutostart(e.target.checked));
  on('#cfg-update-on-start', 'change', e => {
    state.updateOnStart = Boolean(e.target.checked);
    saveValue('updateOnStart', state.updateOnStart);
    syncControlsFromState();
  });
  on('#cfg-check', 'click', () => checkForUpdates(true));
  on('#update-later', 'click', () => {
    $('#update')?.classList.remove('on');
  });
  on('#update-go', 'click', async () => {
    if (!pendingUpdate || installingUpdate) return;
    installingUpdate = true;
    const goBtn = $('#update-go');
    const checkBtn = $('#cfg-check');
    if (goBtn) {
      goBtn.disabled = true;
      goBtn.textContent = 'Installing…';
    }
    if (checkBtn) checkBtn.disabled = true;
    try {
      await pendingUpdate.downloadAndInstall();
      await relaunch();
    } catch {
      installingUpdate = false;
      toast('Update installation failed');
      if (goBtn) {
        goBtn.disabled = false;
        goBtn.textContent = 'Update';
      }
      if (checkBtn) checkBtn.disabled = false;
    }
  });
  on('#cfg-reset', 'click', () => resetSettings());

  // Scroll shadow on #chrome
  const scroller = $('#scroller');
  if (scroller) {
    scroller.addEventListener('scroll', () => {
      const chrome = $('#chrome');
      if (chrome) chrome.classList.toggle('scrolled', scroller.scrollTop > 6);
    });
  }

  // Close settings on outside click
  document.addEventListener('click', e => {
    const panel = $('#settings');
    const btn = $('#btn-settings');
    if (panel && panel.classList.contains('on')) {
      if (!panel.contains(e.target) && (!btn || !btn.contains(e.target))) {
        toggleSettings(false);
      }
    }
  });

  // Focus trap inside modal settings dialog
  on('#settings', 'keydown', e => {
    if (e.key !== 'Tab') return;
    const focusables = getSettingsFocusable();
    if (focusables.length === 0) return;
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  });

  // Keyboard shortcuts (matching Markdown Viewer conventions)
  window.addEventListener('keydown', e => {
    const tag = e.target && e.target.tagName ? e.target.tagName.toLowerCase() : '';
    if (tag === 'input' || tag === 'select' || tag === 'textarea') {
      if (e.key === 'Escape') toggleSettings(false);
      return;
    }
    if (e.key === 'Escape') {
      stop24hPreview();
      toggleSettings(false);
      return;
    }
    // The settings dialog is modal: page shortcuts stay off while it is open.
    if ($('#settings')?.classList.contains('on')) return;
    if (e.ctrlKey || e.metaKey || e.altKey) {
      if (e.key === '0') {
        e.preventDefault();
        $('#zoomval')?.click();
      } else if (e.key === '=' || e.key === '+') {
        e.preventDefault();
        stepKelvin(1);
      } else if (e.key === '-') {
        e.preventDefault();
        stepKelvin(-1);
      }
      return;
    }
    if (e.key === ' ' && (tag === 'button' || e.target?.closest?.('[role="button"]'))) {
      return;
    }
    switch (e.key) {
      case ' ':
        e.preventDefault();
        togglePower();
        break;
      case '+':
      case '=':
        e.preventDefault();
        stepKelvin(1);
        break;
      case '-':
        e.preventDefault();
        stepKelvin(-1);
        break;
      case '0':
        e.preventDefault();
        $('#zoomval')?.click();
        break;
      case 'p':
        e.preventDefault();
        start24hPreview();
        break;
      case 'h':
        e.preventDefault();
        pauseForOneHour();
        break;
      case 'e':
        e.preventDefault();
        cycleEffect();
        break;
      case 'o':
        e.preventDefault();
        toggleOutline();
        break;
      case 't':
        e.preventDefault();
        cycleTheme();
        break;
      case 'w':
        e.preventDefault();
        cycleWidth();
        break;
      case 'f':
        e.preventDefault();
        toggleFont();
        break;
      case ',':
        e.preventDefault();
        toggleSettings();
        break;
    }
  });
}

const boot = (async function boot() {
  applyTheme(state.theme, false);
  applyWidth(state.width, false);
  applyFont(state.font, false);
  toggleOutline(state.outline === 'on');
  applyEffect(state.effect, false, { preserveTimer: true, refresh: false });
  syncControlsFromState();
  renderSidebar();
  bindEvents();

  if (IS_NATIVE) {
    await refreshDisplayList();
    try { await invoke('set_keep_gamma_on_exit', { keep: state.keepOnClose }); } catch { /* ignore */ }
    try { await invoke('set_close_to_tray', { on: state.closeToTray }); } catch { /* ignore */ }
    try { autostartOn = Boolean(await invoke('get_autostart')); } catch { /* ignore */ }
    syncControlsFromState();

    listen('gamma-status', (event) => handleGammaStatus(event.payload)).catch(() => {});
    // Sent by Rust every 30 s: page timers are throttled while hidden in the tray.
    listen('schedule-tick', () => {
      if (!state.previewing) refreshOutput();
    }).catch(() => {});

    try {
      const ver = await getVersion();
      const vEl = $('#cfg-version');
      if (vEl && ver) vEl.textContent = `v${ver}`;
    } catch { /* ignore */ }
  } else {
    const updField = $('#cfg-update');
    const updStartField = $('#cfg-update-start-field');
    const keepField = $('#cfg-restore-quit-field');
    const trayField = $('#cfg-tray-field');
    if (trayField) trayField.style.display = 'none';
    if (updField) updField.style.display = 'none';
    if (updStartField) updStartField.style.display = 'none';
    if (keepField) keepField.style.display = 'none';
  }

  refreshOutput();

  if (IS_NATIVE && state.updateOnStart) {
    checkForUpdates(false);
  }

  // Periodic 30-second schedule tick (the desktop app also gets one from Rust)
  setInterval(() => {
    if (!state.previewing) refreshOutput();
  }, 30000);
})();
