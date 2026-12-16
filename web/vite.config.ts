import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { defineConfig, type Plugin } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { projectClasses, renameClasses } from './scripts/compact-classes.ts';

const backend = 'http://127.0.0.1:8080';
// The backend's origin guard compares Origin with NANORSS_BASE_URL, which mise sets to this origin in development.
// Requests proxied from Vite's own origin are presented as the backend's.
const backendOrigin = 'http://localhost:8080';
const proxy = () => ({ target: backend, headers: { origin: backendOrigin } });

// Design tokens are private to these two stylesheets. Keep source names readable and ship shorter names.
function compactTokens(): Plugin {
  const source = readFileSync(new URL('./src/styles/tokens.css', import.meta.url), 'utf8');
  const tokens = [...new Set([...source.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]!))];
  const names = new Map(tokens.map((name, i) => [name, `--n${i.toString(36)}`]));
  return {
    name: 'compact-tokens',
    apply: 'build',
    enforce: 'pre',
    transform(css, id) {
      if (/\/src\/styles\/(?:app|tokens)\.css$/.test(id)) {
        return css
          .replace(/(?<![\w-])--[\w-]+(?=\s*:)/g, (name) => names.get(name) ?? name)
          .replace(/var\((--[\w-]+)/g, (_, name: string) => `var(${names.get(name) ?? name}`);
      }
    },
  };
}

// Class names are private to the sources too: the stylesheet, the views, the scripts and index.html that name them
// (see scripts/compact-classes.ts for what is kept as it is). Source names stay readable; the build ships short ones.
function compactClasses(): Plugin {
  const { plan, rewritten } = projectClasses(new URL('./', import.meta.url));
  return {
    name: 'compact-classes',
    apply: 'build',
    enforce: 'pre',
    transform(code, id) {
      if (rewritten.has(pathToFileURL(id.split('?')[0]!).href)) return renameClasses(code, plan);
    },
    transformIndexHtml: (html) => renameClasses(html, plan),
  };
}

export default defineConfig({
  plugins: [svelte(), compactTokens(), compactClasses()],
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    emptyOutDir: true,
    target: 'es2022',
    sourcemap: false,
    // Keep every script/style as an external file so CSP `script-src 'self'` holds.
    assetsInlineLimit: 0,
    // One chunk and no dynamic import: there is never a modulepreload link for the polyfill to act on.
    modulePreload: { polyfill: false },
  },
  server: {
    proxy: {
      '/api': proxy(),
      '/p/': proxy(),
      '/healthz': proxy(),
    },
  },
});
