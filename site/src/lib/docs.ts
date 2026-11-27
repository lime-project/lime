import { getCollection } from 'astro:content';
import { url } from './url';

export async function docsSorted() {
  return (await getCollection('docs')).sort((a, b) => a.data.order - b.data.order);
}

/** Table of contents for the docs side column. */
export async function docsNav() {
  const docs = await docsSorted();
  return {
    title: 'Docs',
    links: docs.map((d) => ({ href: url(`/docs/${d.id}/`), label: d.data.nav ?? d.data.title })),
  };
}
