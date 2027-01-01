// Imports a packaged release into the website:
//   npm run release:import -- ..\dist\0.1.0-alpha.1 [--date 2026-11-27] [--publish] [--dmg <Lime-x.dmg>]
//
// * reads SHA256SUMS.txt and file sizes -> src/data/release.json
// * copies the signed feed (alpha.json / <channel>.json) -> public/updates/
// * --dmg adds the macOS disk image (built and signed on a Mac, so it is not
//   in the Windows build's SHA256SUMS.txt): its size and SHA-256 are computed here
// Without --publish the checksums are written but the Download page keeps
// showing them as "not yet published" (use this for dry runs / dev builds).
import { readFileSync, writeFileSync, statSync, copyFileSync, existsSync } from 'node:fs';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const site = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const args = process.argv.slice(2);
const dir = args.find((a) => !a.startsWith('--'));
if (!dir) {
  console.error('usage: npm run release:import -- <dist/version folder> [--date YYYY-MM-DD] [--publish]');
  process.exit(1);
}
const opt = (k) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : undefined; };
const version = path.basename(path.resolve(dir));
const sums = readFileSync(path.join(dir, 'SHA256SUMS.txt'), 'utf8')
  .split(/\r?\n/).filter(Boolean)
  .map((l) => l.match(/^([0-9a-f]{64})\s+\*?(.+)$/i)).filter(Boolean)
  .map(([, sha, name]) => ({ sha256: sha.toLowerCase(), name: name.trim() }));

const pick = (re, kind) => {
  const f = sums.find((s) => re.test(s.name));
  if (!f) throw new Error(`no ${kind} file in SHA256SUMS.txt`);
  return { kind, name: f.name, size: statSync(path.join(dir, f.name)).size, sha256: f.sha256 };
};
const files = [pick(/^LimeSetup-.*\.exe$/i, 'setup'), pick(/-portable\.zip$/i, 'portable')];
const dmg = opt('--dmg');
if (dmg) {
  const bytes = readFileSync(dmg);
  files.push({ kind: 'dmg', name: path.basename(dmg), size: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') });
}
const channel = version.includes('-') ? version.split('-')[1].split('.')[0] : 'stable';
const out = path.join(site, 'src', 'data', 'release.json');
const prev = JSON.parse(readFileSync(out, 'utf8'));
const data = {
  $comment: prev.$comment,
  version,
  channel,
  date: opt('--date') ?? new Date().toISOString().slice(0, 10),
  published: args.includes('--publish'),
  files,
};
writeFileSync(out, JSON.stringify(data, null, 2) + '\n');
console.log(`wrote ${path.relative(site, out)} (${version}, published=${data.published})`);

const feed = path.join(dir, `${channel}.json`);
if (existsSync(feed)) {
  copyFileSync(feed, path.join(site, 'public', 'updates', `${channel}.json`));
  console.log(`copied ${channel}.json -> public/updates/`);
} else {
  console.warn(`warning: ${feed} not found; update feed not copied`);
}
