// Generates a small, entirely fictional music library for website screenshots:
// silent FLAC files with tags and original procedural cover art (no real
// artists, albums or artwork). Needs ffmpeg and metaflac on PATH (or
// FFMPEG / METAFLAC env vars).
//
//   node scripts/demo-library.mjs <out-dir>
//
// The screenshots on the site were made by pointing APPDATA, LOCALAPPDATA and
// USERPROFILE at a scratch folder, scanning <out-dir> in Lime and then
// launching Lime with its debug/demo flags (see README.md, "Screenshots").
import { execFileSync } from 'node:child_process';
import { mkdirSync, existsSync } from 'node:fs';
import path from 'node:path';
import sharp from 'sharp';

const out = path.resolve(process.argv[2] ?? 'demo-library');
const FFMPEG = process.env.FFMPEG ?? 'ffmpeg';
const METAFLAC = process.env.METAFLAC ?? 'metaflac';

// Fictional catalogue. [artist, album, year, genre, cover style, palette, tracks]
const words = `Amber Signal Harbour Static Lantern Meridian Paper Satellite Velvet Orbit Cascade Ember Northern Glass
Hollow Lights Tidal Morning Copper Wire Echo Field Silver Line Quiet Engine Orchard Neon Drift Window Summer Rain Atlas
Low Tide Golden Hour Slow Motion Open Road Paper Moon Second Floor Blue Hour Long Weekend Radio Garden Night Bus`.split(/\s+/);

const albums = [
  ['The Paper Lanterns', 'Harbour Lights', 2004, 'Indie', 'sun', ['#ff9f1c', '#2ec4b6', '#011627']],
  ['Mira Okonkwo', 'Blue Hour', 2019, 'Jazz', 'rings', ['#1d3557', '#a8dadc', '#f1faee']],
  ['Velvet Orbit', 'Satellite Hearts', 2011, 'Electronic', 'grid', ['#7400b8', '#48bfe3', '#80ffdb']],
  ['Northern Glass', 'Cold Weather Songs', 2008, 'Alternative', 'stripes', ['#264653', '#e9c46a', '#f4a261']],
  ['Copper Wire', 'Static & Signal', 2015, 'Rock', 'bolt', ['#9d0208', '#ffba08', '#1b1b1e']],
  ['Lena Varga', 'Orchard', 2021, 'Folk', 'hills', ['#606c38', '#fefae0', '#dda15e']],
  ['Tidal Engine', 'Low Tide', 2006, 'Electronic', 'waves', ['#03045e', '#00b4d8', '#caf0f8']],
  ['The Long Weekend', 'Open Road', 2013, 'Pop', 'sun', ['#ef476f', '#ffd166', '#073b4c']],
  ['Quiet Machines', 'Second Floor', 2017, 'Ambient', 'rings', ['#2b2d42', '#8d99ae', '#edf2f4']],
  ['Amber Signal', 'Golden Hour', 2009, 'Soul', 'type', ['#bc6c25', '#fefae0', '#283618']],
  ['Neon Drift', 'Night Bus', 2020, 'Synthwave', 'grid', ['#f72585', '#4361ee', '#10002b']],
  ['Hollow Field', 'Echoes From The Barn', 2005, 'Country', 'hills', ['#8c5e34', '#f2e8cf', '#386641']],
  ['Kasimir Holt Trio', 'Meridian', 2012, 'Jazz', 'type', ['#003049', '#fcbf49', '#eae2b7']],
  ['Paper Moon Radio', 'Late Transmission', 2003, 'Indie', 'rings', ['#3d405b', '#f2cc8f', '#e07a5f']],
  ['Silver Line', 'Commuter', 2016, 'Electronic', 'stripes', ['#14213d', '#fca311', '#e5e5e5']],
  ['Ada Moreau', 'Window Seat', 2018, 'Singer-Songwriter', 'waves', ['#6d597a', '#eaac8b', '#355070']],
  ['The Garden Radio', 'Summer Rain', 2010, 'Pop', 'sun', ['#06d6a0', '#118ab2', '#fffcf2']],
  ['Cascade', 'Slow Motion', 2014, 'Post-Rock', 'bolt', ['#22223b', '#c9ada7', '#4a4e69']],
  ['Ember Atlas', 'Maps For Nowhere', 2022, 'Alternative', 'grid', ['#d00000', '#faa307', '#370617']],
  ['Juno Park', 'Polaroids', 2007, 'Pop', 'type', ['#ffafcc', '#a2d2ff', '#3a0ca3']],
  ['Orchestra of Small Hours', 'Nocturnes', 2001, 'Classical', 'rings', ['#0b090a', '#d3d3d3', '#a4161a']],
  ['Lantern Club', 'Basement Tapes Vol. 2', 2002, 'Rock', 'stripes', ['#335c67', '#fff3b0', '#e09f3e']],
  ['Signal Hill', 'Weather Report', 2023, 'Folk', 'hills', ['#457b9d', '#f1faee', '#e63946']],
  ['Mosaic Avenue', 'Tiles', 2019, 'Electronic', 'grid', ['#2a9d8f', '#e76f51', '#264653']],
];

const hash = (s) => [...s].reduce((h, c) => (Math.imul(h ^ c.charCodeAt(0), 16777619) >>> 0), 2166136261);
function rng(seed) {
  let x = seed || 1;
  return () => ((x = Math.imul(x ^ (x >>> 15), 2246822507) + 0x9e3779b9 >>> 0) % 100000) / 100000;
}

function esc(s) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
}

function cover([artist, album, , , style, [a, b, c]]) {
  const r = rng(hash(album));
  let art = '';
  switch (style) {
    case 'sun':
      art = `<rect width="600" height="600" fill="${c}"/>
        <circle cx="300" cy="300" r="170" fill="${a}"/>
        ${[0, 1, 2, 3, 4, 5].map((i) => `<rect x="0" y="${320 + i * 34}" width="600" height="${10 + i * 3}" fill="${c}"/>`).join('')}
        <path d="M0 470 Q150 420 300 460 T600 440 V600 H0Z" fill="${b}"/>`;
      break;
    case 'rings':
      art = `<rect width="600" height="600" fill="${a}"/>
        ${[260, 210, 160, 110, 60].map((rr, i) => `<circle cx="${300 + r() * 40 - 20}" cy="${280 + r() * 40 - 20}" r="${rr}" fill="none" stroke="${i % 2 ? b : c}" stroke-width="${8 + r() * 18}" opacity="${0.6 + r() * 0.4}"/>`).join('')}`;
      break;
    case 'grid':
      art = `<rect width="600" height="600" fill="${c}"/>
        ${Array.from({ length: 36 }, (_, i) => {
          const x = (i % 6) * 100, y = Math.floor(i / 6) * 100, k = r();
          return k > 0.45 ? `<rect x="${x + 8}" y="${y + 8}" width="84" height="84" rx="${k > 0.8 ? 42 : 6}" fill="${k > 0.7 ? a : b}" opacity="${0.55 + k * 0.45}"/>` : '';
        }).join('')}`;
      break;
    case 'stripes':
      art = `<rect width="600" height="600" fill="${c}"/>
        <g transform="rotate(-30 300 300)">${Array.from({ length: 14 }, (_, i) => `<rect x="-200" y="${-200 + i * 72}" width="1000" height="${20 + r() * 30}" fill="${i % 3 ? a : b}"/>`).join('')}</g>`;
      break;
    case 'bolt':
      art = `<rect width="600" height="600" fill="${c}"/>
        <polygon points="330,40 150,340 290,340 250,560 460,230 320,230 400,40" fill="${a}"/>
        <polygon points="330,40 150,340 290,340 250,560" fill="${b}" opacity="0.35"/>`;
      break;
    case 'hills':
      art = `<rect width="600" height="600" fill="${b}"/>
        <circle cx="${150 + r() * 300}" cy="170" r="60" fill="${c}"/>
        <path d="M0 380 Q160 280 320 360 T600 330 V600 H0Z" fill="${a}" opacity="0.75"/>
        <path d="M0 450 Q200 380 380 450 T600 430 V600 H0Z" fill="${a}"/>`;
      break;
    case 'waves':
      art = `<rect width="600" height="600" fill="${a}"/>
        ${Array.from({ length: 9 }, (_, i) => `<path d="M-20 ${120 + i * 50} Q 75 ${80 + i * 50 + r() * 40} 150 ${120 + i * 50} T 300 ${120 + i * 50} T 450 ${120 + i * 50} T 620 ${120 + i * 50}" fill="none" stroke="${i % 2 ? b : c}" stroke-width="14" stroke-linecap="round"/>`).join('')}`;
      break;
    case 'type':
      art = `<rect width="600" height="600" fill="${a}"/>
        <text x="40" y="330" font-family="Georgia, serif" font-size="250" font-weight="bold" fill="${b}" opacity="0.9">${esc(album[0])}</text>
        <rect x="40" y="380" width="520" height="6" fill="${c}"/>`;
      break;
  }
  const dark = style === 'type' ? c : '#ffffff';
  return `<svg xmlns="http://www.w3.org/2000/svg" width="600" height="600" viewBox="0 0 600 600">${art}
    <text x="40" y="520" font-family="Trebuchet MS, Verdana, sans-serif" font-size="30" font-weight="bold" fill="${dark}">${esc(artist.toUpperCase())}</text>
    <text x="40" y="560" font-family="Trebuchet MS, Verdana, sans-serif" font-size="26" fill="${dark}" opacity="0.85">${esc(album)}</text></svg>`;
}

function title(r) {
  const n = 1 + Math.floor(r() * 3);
  const t = Array.from({ length: n }, () => words[Math.floor(r() * words.length)]);
  return [...new Set(t)].join(' ');
}

mkdirSync(out, { recursive: true });
for (const al of albums) {
  const [artist, album, year, genre] = al;
  const dir = path.join(out, artist.replace(/[^\w &.-]/g, ''), album.replace(/[^\w &.-]/g, ''));
  mkdirSync(dir, { recursive: true });
  const jpg = path.join(dir, 'cover.jpg');
  await sharp(Buffer.from(cover(al))).jpeg({ quality: 88 }).toFile(jpg);
  const r = rng(hash(artist + album));
  const n = 7 + Math.floor(r() * 6);
  for (let i = 1; i <= n; i++) {
    const t = title(r);
    const secs = 150 + Math.floor(r() * 200);
    const f = path.join(dir, `${String(i).padStart(2, '0')} ${t}.flac`);
    if (existsSync(f)) continue;
    execFileSync(FFMPEG, ['-v', 'error', '-f', 'lavfi', '-i', 'anullsrc=r=44100:cl=stereo', '-t', String(secs), '-c:a', 'flac', '-y', f]);
    const tags = { ARTIST: artist, ALBUMARTIST: artist, ALBUM: album, TITLE: t, DATE: String(year), GENRE: genre, TRACKNUMBER: String(i), TRACKTOTAL: String(n), DISCNUMBER: '1', DISCTOTAL: '1' };
    execFileSync(METAFLAC, ['--remove-all-tags', ...Object.entries(tags).map(([k, v]) => `--set-tag=${k}=${v}`), `--import-picture-from=${jpg}`, f]);
  }
  console.log(`${artist} - ${album}: ${n} tracks`);
}
