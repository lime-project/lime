// Draws the blank silver CD-R (src/assets/home/disc.webp) that the homepage writes on.
//   CHROME_PATH=<chromium> node scripts/disc.mjs
import { chromium } from 'playwright-core';
import sharp from 'sharp';
import { fileURLToPath } from 'node:url';
const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH });
const page = await browser.newPage();
const data = await page.evaluate(() => {
  const N = 1700, R = N / 2 - 4, C = N / 2, TAU = Math.PI * 2;
  const c = Object.assign(document.createElement('canvas'), { width: N, height: N });
  const g = c.getContext('2d'), im = g.createImageData(N, N);
  let s = 3; const rnd = () => ((s = (s * 1664525 + 1013904223) >>> 0) / 4294967296);
  const groove = Array.from({ length: N }, () => rnd() - 0.5);
  const lobe = (a, at, w) => { let d = Math.abs(((a - at + Math.PI * 3) % TAU) - Math.PI); return Math.exp(-(d * d) / (w * w)); };
  const hue = (t) => [0, 1, 2].map((k) => 0.5 + 0.5 * Math.cos(TAU * (t - k / 3)));
  for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {
    const dx = x - C, dy = y - C, r = Math.hypot(dx, dy) / R, a = (Math.atan2(dy, dx) + TAU) % TAU;
    if (r > 1.001 || r < 0.062) continue;
    const i = (y * N + x) * 4, edge = Math.min(1, (1.001 - r) * R / 1.6, (r - 0.062) * R / 1.6);
    let v = 206, col = [0, 0, 0], al = 255;
    if (r > 0.31) {
      // Brushed silver: two bright wedges, faint grooves, a breath of rainbow beside them.
      const w = lobe(a, 5.35, 0.3) + lobe(a, 2.2, 0.3), dk = lobe(a, 0.5, 0.55) + lobe(a, 3.7, 0.55);
      v = 214 + w * 38 - dk * 20 + groove[Math.floor(r * 840)] * 5 + (rnd() - 0.5) * 4;
      for (const at of [5.35, 2.2]) for (const side of [-1, 1]) {
        const k = lobe(a, at + side * 0.42, 0.2) * 34 * Math.min(1, (r - 0.31) * 4), h = hue(r * 1.5 + side * 0.2);
        col = col.map((q, n) => q + (h[n] - 0.55) * k);
      }
      if (r > 0.975) v -= 16; if (r > 0.992) v += 34;
    } else {
      // Clear plastic hub with its moulded rings.
      v = 226; al = 205;
      for (const [q, m] of [[0.31, -70], [0.295, 22], [0.225, -34], [0.215, 24], [0.16, -26], [0.15, 18], [0.07, -60]]) v += m * Math.exp(-(((r - q) * R) ** 2) / 14);
      v += (lobe(a, 5.35, 0.3) + lobe(a, 2.2, 0.3)) * 16;
    }
    im.data[i] = v - 3 + col[0]; im.data[i + 1] = v + col[1]; im.data[i + 2] = v + col[2]; im.data[i + 3] = al * Math.max(0, edge);
  }
  g.putImageData(im, 0, 0);
  return c.toDataURL('image/png');
});
await browser.close();
const out = fileURLToPath(new URL('../src/assets/home/disc.webp', import.meta.url));
console.log((await sharp(Buffer.from(data.split(',')[1], 'base64')).webp({ quality: 84 }).toFile(out)).size);
