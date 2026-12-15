import { createHash } from 'node:crypto';
import type { IncomingMessage, ServerResponse } from 'node:http';
import react from '@vitejs/plugin-react';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';
import { mockApi } from './mock/server.ts';

type Middlewares = { use: (fn: (req: IncomingMessage, res: ServerResponse, next: () => void) => void) => void };

/**
 * Refuses the /api calls a browser marks as sent by another website.
 * The dev server forwards /api to the engine, whose API asks for no login, so this door must open for the console's own page only.
 * A program that is no browser sends no such mark and passes: it could call the engine directly anyway.
 */
function ownPageOnly(): Plugin {
  const guard = (middlewares: Middlewares): void => {
    middlewares.use((req, res, next) => {
      // The same prefix the proxy forwards, so nothing it forwards escapes the check.
      if (!req.url?.startsWith('/api')) return next();
      const site: unknown = req.headers['sec-fetch-site'];
      const origin: unknown = req.headers.origin;
      const fromElsewhere =
        (typeof site === 'string' && site !== 'same-origin' && site !== 'none') ||
        (typeof origin === 'string' && origin !== `http://${String(req.headers.host)}`);
      if (!fromElsewhere) return next();
      res.statusCode = 403;
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ error: 'The console answers its own page only.' }));
    });
  };
  return {
    name: 'foundry-own-page-only',
    configureServer: (server) => guard(server.middlewares),
    configurePreviewServer: (server) => guard(server.middlewares),
  };
}

/**
 * The built page says what it may load: its own files and, for pictures only, GitHub's raw host; no other outside address,
 * no inline code but theme line.
 * Only the build gets it: the dev server adds inline code of its own.
 */
function closedPage(): Plugin {
  return {
    name: 'foundry-closed-page',
    apply: 'build',
    transformIndexHtml: {
      order: 'post',
      handler(html) {
        const inline = [...html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g)].map((m) => `'sha256-${createHash('sha256').update(m[1] ?? '').digest('base64')}'`);
        const policy = [
          "default-src 'none'",
          `script-src 'self' ${inline.join(' ')}`.trim(),
          "style-src 'self'",
          "font-src 'self'",
          // The pictures a product check stored are served by GitHub from this one host, which holds raw repository files
          // only: allowing it lets the panel and the Gallery show them, and no other outside address is opened.
          "img-src 'self' data: https://raw.githubusercontent.com",
          "connect-src 'self'",
          "base-uri 'none'",
          "form-action 'none'",
        ].join('; ');
        const out = html.replace(/<head>/i, `<head>\n    <meta http-equiv="Content-Security-Policy" content="${policy}" />`);
        if (out === html) throw new Error('index.html has no <head> to carry the page policy');
        return out;
      },
    },
  };
}

/** Where the engine publishes its API on this machine (its port 3200), unless `FOUNDRY_ENGINE_URL` names another address. */
const ENGINE_URL = 'http://127.0.0.1:3200';

export default defineConfig(({ mode }) => {
  // `npm run dev:mock` serves made-up tickets from this machine and never calls the engine or GitHub.
  const mock = mode === 'mock';
  return {
    plugins: [react(), ownPageOnly(), closedPage(), ...(mock ? [mockApi()] : [])],
    // No `.env` file is read: the one setting comes from the environment of the command.
    envDir: false,
    server: {
      host: '127.0.0.1',
      port: mock ? 5181 : 5180,
      strictPort: true,
      // The browser's own `Host` and `Origin` go through as they are, so the engine sees a call from this page.
      proxy: mock ? undefined : { '/api': { target: process.env.FOUNDRY_ENGINE_URL || ENGINE_URL } },
    },
    // The preview of a build forwards nothing: the built page is meant to be served by the engine itself.
    preview: { host: '127.0.0.1', port: 5182, strictPort: true, proxy: {} },
    // No file is ever folded into the page as a data: address, which the page policy would refuse for fonts.
    build: { target: 'es2022', assetsInlineLimit: 0 },
    test: { environment: 'node', include: ['src/**/*.test.ts'] },
  };
});
