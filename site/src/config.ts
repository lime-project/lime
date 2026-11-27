/**
 * Site-wide settings. EVERY external link on the site is derived from the
 * values in this file, so filling in the placeholders below is all it takes
 * once the GitHub repository exists.
 *
 * SITE_URL / BASE_PATH can also be supplied by the environment at build time
 * (the GitHub Actions workflow does this automatically from the Pages
 * settings), which wins over the values here.
 */

// ---- Placeholders: fill these in -----------------------------------------

/** GitHub repository, e.g. "https://github.com/someone/lime". */
export const REPO_URL = 'https://github.com/lime-project/lime';

/** Public origin of this website (no trailing slash), e.g.
 *  "https://someone.github.io" or "https://lime-player.example". */
export const SITE_URL_DEFAULT = 'https://lime-project.github.io';

/** Path the site is served under: "/REPO/" for https://OWNER.github.io/REPO/,
 *  or "/" for a custom domain. Must start and end with "/". */
export const BASE_PATH_DEFAULT = '/lime/';

// ---- Derived (normally no need to edit) ----------------------------------

const env = (k: string): string | undefined =>
  (typeof process !== 'undefined' ? process.env?.[k] : undefined) || undefined;

/** Origin of the deployed site. */
export const SITE_URL = (env('SITE_URL') ?? SITE_URL_DEFAULT).replace(/\/+$/, '');

/** Base path, always with leading + trailing slash. */
export const BASE_PATH = ('/' + (env('BASE_PATH') ?? BASE_PATH_DEFAULT) + '/').replace(/\/{2,}/g, '/');

/** All releases on GitHub. */
export const RELEASES_URL = `${REPO_URL}/releases`;

/** New issue form (bug reports). */
export const NEW_ISSUE_URL = `${REPO_URL}/issues/new`;

/** Git tag for a version: v0.1.0-alpha.1 */
export const tagFor = (version: string) => `v${version}`;

/** Release page for one version. */
export const releasePage = (version: string) => `${RELEASES_URL}/tag/${tagFor(version)}`;

/** Direct download of a release asset. */
export const releaseAsset = (version: string, file: string) =>
  `${RELEASES_URL}/download/${tagFor(version)}/${encodeURIComponent(file)}`;

/** Third-party notices shipped with the app (THIRD-PARTY-NOTICES.txt). */
export const THIRD_PARTY_URL = `${REPO_URL}/blob/main/THIRD-PARTY-NOTICES.txt`;

/** License file in the repository. */
export const LICENSE_URL = `${REPO_URL}/blob/main/LICENSE`;

/** Absolute URL of the signed update feed served by this site
 *  (public/updates/alpha.json). Lime's updater must point here. */
export const UPDATE_FEED_URL = `${SITE_URL}${BASE_PATH}updates/alpha.json`;

export const SITE = {
  name: 'Lime',
  tagline: 'Your music. Lossless, organised, everywhere.',
  description:
    'Lime is a free, library-first music manager for Windows: a FLAC-first library, secure CD ripping with AccurateRip, smart iPod sync that fits your collection, a 3D album flow and more.',
  /** Lime's license (SPDX id, as in Cargo.toml) and its display name. */
  license: 'GPL-3.0-only',
  licenseName: 'GNU GPL v3',
  publisher: 'The Lime project',
};
