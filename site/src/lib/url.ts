/** Internal link with the configured base path: url('/download/') → '/REPO/download/'. */
export function url(path = '/'): string {
  const base = import.meta.env.BASE_URL.replace(/\/?$/, '/');
  return base + path.replace(/^\/+/, '');
}

