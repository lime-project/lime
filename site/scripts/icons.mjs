// Renders the Lime icon from the app's own renderer (crates/lime/src/icon.rs)
// via tools/icon-export, then writes the favicon set into public/ and the
// logo into src/assets/brand/. Needs a Rust toolchain. Run: npm run icons
import { execFileSync } from 'node:child_process';
import { mkdirSync, copyFileSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import sharp from 'sharp';

const site = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const tool = path.join(site, 'tools', 'icon-export');
const tmp = path.join(tool, 'out');
const target = process.env.CARGO_TARGET_DIR ?? path.join(site, '..', 'target-site', 'icon-export');

execFileSync('cargo', ['run', '--release', '-q', '--', tmp], {
  cwd: tool,
  stdio: 'inherit',
  env: { ...process.env, CARGO_TARGET_DIR: target },
});

const pub = path.join(site, 'public');
const brand = path.join(site, 'src', 'assets', 'brand');
mkdirSync(path.join(pub, 'icons'), { recursive: true });
mkdirSync(brand, { recursive: true });

const png = (src, dst) =>
  sharp(path.join(tmp, src)).png({ compressionLevel: 9, palette: false }).toFile(dst);

copyFileSync(path.join(tmp, 'favicon.ico'), path.join(pub, 'favicon.ico'));
await png('lime-32.png', path.join(pub, 'icons', 'lime-32.png'));
await png('lime-180.png', path.join(pub, 'apple-touch-icon.png'));
await png('lime-192.png', path.join(pub, 'icons', 'lime-192.png'));
await png('lime-512.png', path.join(pub, 'icons', 'lime-512.png'));
// Source images for astro:assets (resized/optimised at build time).
await png('lime-16.png', path.join(brand, 'lime-16.png'));
await png('lime-32.png', path.join(brand, 'lime-32.png'));
await png('lime-512.png', path.join(brand, 'lime-512.png'));
rmSync(tmp, { recursive: true, force: true });
console.log('icons written to public/ and src/assets/brand/');
