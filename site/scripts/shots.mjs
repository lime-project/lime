// Screenshots of the built site (desktop + phone) for review.
//   npm run build && npm run preview   (in another terminal)
//   node scripts/shots.mjs <out-dir> [base-url]
// Uses playwright-core with an existing Chromium/Chrome/Edge (set CHROME_PATH).
import { chromium } from 'playwright-core';
import { existsSync, mkdirSync } from 'node:fs';
import path from 'node:path';

const out = path.resolve(process.argv[2] ?? 'shots');
const base = (process.argv[3] ?? 'http://localhost:4321/REPO/').replace(/\/?$/, '/');
const candidates = [
  process.env.CHROME_PATH,
  path.join(process.env.LOCALAPPDATA ?? '', 'ms-playwright/chromium-1223/chrome-win64/chrome.exe'),
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].filter(Boolean);
const executablePath = candidates.find((p) => existsSync(p));
if (!executablePath) throw new Error('no Chromium-based browser found; set CHROME_PATH');
mkdirSync(out, { recursive: true });

const pages = (process.env.PAGES ?? 'home:,features:features/,download:download/,docs:docs/ripping/,faq:faq/').split(',').map((s) => s.split(':'));
const views = [
  { name: 'desktop', viewport: { width: 1280, height: 900 }, deviceScaleFactor: 1 },
  { name: 'phone', viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true },
];
const browser = await chromium.launch({ executablePath });
for (const v of views) {
  const ctx = await browser.newContext({ viewport: v.viewport, deviceScaleFactor: v.deviceScaleFactor, isMobile: v.isMobile, hasTouch: v.hasTouch });
  const page = await ctx.newPage();
  for (const [name, p] of pages) {
    await page.goto(base + p, { waitUntil: 'networkidle' });
    // Load lazy images before the full-page capture.
    await page.evaluate(async () => {
      for (const img of document.querySelectorAll('img[loading="lazy"]')) img.loading = 'eager';
      for (let y = 0; y < document.body.scrollHeight; y += 400) {
        window.scrollTo(0, y);
        await new Promise((r) => setTimeout(r, 60));
      }
      window.scrollTo(0, 0);
      await Promise.all([...document.images].map((i) => i.decode().catch(() => {})));
      await new Promise((r) => setTimeout(r, 400));
    });
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    const file = path.join(out, `${process.env.PREFIX ?? 'site'}_${name}_${v.name}.png`);
    await page.screenshot({ path: file, fullPage: true });
    console.log(`${file}${overflow > 0 ? `  HORIZONTAL OVERFLOW ${overflow}px` : ''}`);
  }
  await ctx.close();
}
await browser.close();
