import { defineConfig } from 'astro/config';
import sitemap from '@astrojs/sitemap';
import { SITE_URL, BASE_PATH } from './src/config';

// https://docs.astro.build/en/reference/configuration-reference/
export default defineConfig({
  site: SITE_URL,
  base: BASE_PATH,
  trailingSlash: 'ignore',
  // Keep inter-element whitespace (Astro's compressor drops spaces at line breaks).
  compressHTML: false,
  build: { format: 'directory' },
  integrations: [sitemap()],
  image: {
    // Screenshots are local; responsive srcsets are generated at build time.
    layout: 'constrained',
  },
  markdown: {
    syntaxHighlight: false,
  },
  devToolbar: { enabled: false },
});
