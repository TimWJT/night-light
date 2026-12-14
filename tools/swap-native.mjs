// Tauri `build.beforeBundleCommand`: runs after the Tauri binary compiles and before
// the NSIS installer is packed. Builds the native Win32 exe (native/) and copies it over
// src-tauri/target/<profile>/night-light.exe, so the Tauri installer (and its minisign
// updater artifacts) ship the native app. Same exe name, install folder, settings and
// Run entry as the Tauri build, so installed copies upgrade in place.
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const manifest = join(root, 'native', 'Cargo.toml');

execFileSync('cargo', ['build', '--release', '--manifest-path', manifest], { stdio: 'inherit' });

const built = join(root, 'native', 'target', 'release', 'night-light.exe');
const profile = process.env.TAURI_ENV_DEBUG === 'true' ? 'debug' : 'release';
const triple = process.env.TAURI_ENV_TARGET_TRIPLE;
const base = process.env.CARGO_TARGET_DIR || join(root, 'src-tauri', 'target');
// With an explicit --target, Cargo puts the binary under target/<triple>/<profile>.
const candidates = [join(base, triple || '', profile, 'night-light.exe'), join(base, profile, 'night-light.exe')];
const target = candidates.find((p) => existsSync(p));
if (!target) {
  console.error(`swap-native: no Tauri binary found at ${candidates.join(' or ')}`);
  process.exit(1);
}

const before = statSync(target).size;
copyFileSync(built, target);
const after = statSync(target).size;
console.log(`swap-native: ${target} replaced by the native build (${before} -> ${after} bytes)`);
