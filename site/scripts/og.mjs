// Builds public/og.png (1200x630 social preview) in the site's own style:
// green pinstriped banner, the Lime icon and the product name. Run: npm run og
import sharp from 'sharp';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const site = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const logo = await sharp(path.join(site, 'src/assets/brand/lime-512.png')).resize(300, 300).toBuffer();
const svg = Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5fae23"/><stop offset=".5" stop-color="#3f8d16"/><stop offset="1" stop-color="#2c6e0e"/></linearGradient>
    <pattern id="p" width="6" height="6" patternUnits="userSpaceOnUse"><rect width="6" height="2" fill="#fff" fill-opacity=".06"/></pattern>
    <radialGradient id="r" cx=".85" cy=".1" r=".45"><stop offset="0" stop-color="#d6ff82" stop-opacity=".4"/><stop offset="1" stop-color="#d6ff82" stop-opacity="0"/></radialGradient>
  </defs>
  <rect width="1200" height="630" fill="url(#g)"/>
  <rect width="1200" height="630" fill="url(#p)"/>
  <rect width="1200" height="630" fill="url(#r)"/>
  <rect y="520" width="1200" height="110" fill="#f2f8ea"/>
  <rect y="516" width="1200" height="4" fill="#1d4f06"/>
  <text x="463" y="283" font-family="Arial Black, Verdana, sans-serif" font-weight="900" font-size="150" fill="#1b4a05">Lime</text>
  <text x="455" y="275" font-family="Arial Black, Verdana, sans-serif" font-weight="900" font-size="150" fill="#fff">Lime</text>
  <text x="460" y="345" font-family="Verdana, Tahoma, sans-serif" font-style="italic" font-size="32" fill="#f0ffd6">Your music. Lossless, organised, everywhere.</text>
  <text x="460" y="410" font-family="Verdana, Tahoma, sans-serif" font-weight="bold" font-size="26" fill="#fff6a8">Free music manager for Windows 10 &amp; 11</text>
  <text x="90" y="585" font-family="Verdana, Tahoma, sans-serif" font-size="28" fill="#1f4f08">FLAC library · secure CD ripping · iPod sync · 3D album flow</text>
</svg>`);
await sharp(svg)
  .composite([{ input: logo, left: 110, top: 120 }])
  .png({ compressionLevel: 9 })
  .toFile(path.join(site, 'public/og.png'));
console.log('wrote public/og.png');
