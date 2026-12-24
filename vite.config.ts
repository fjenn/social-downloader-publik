import { defineConfig, Plugin, UserConfig } from 'vite';
import vue from '@vitejs/plugin-vue';
import tailwindcss from '@tailwindcss/vite';
import { readFileSync } from 'node:fs';

const appName = (JSON.parse(readFileSync(new URL('./src-tauri/tauri.conf.json', import.meta.url), 'utf8')) as { productName: string }).productName;

const host = process.env.TAURI_DEV_HOST;

const isE2E = process.env.E2E === 'true';
const isDev = process.env.DEV === 'true';

// The translator's worker loads its two neighbours by name, so the three files
// ship unbundled in /translator/.
function translator(): Plugin {
  const dir = new URL('./node_modules/@browsermt/bergamot-translator/worker/', import.meta.url);
  const files = ['translator-worker.js', 'bergamot-translator-worker.js', 'bergamot-translator-worker.wasm'];
  return {
    name: 'translator-files',
    generateBundle() {
      for (const file of files) {
        this.emitFile({ type: 'asset', fileName: `translator/${file}`, source: readFileSync(new URL(file, dir)) });
      }
    },
    configureServer(server) {
      server.middlewares.use('/translator', (req, res, next) => {
        const file = files.find(name => req.url === `/${name}`);
        if (!file) return next();
        res.setHeader('Content-Type', file.endsWith('.wasm') ? 'application/wasm' : 'text/javascript');
        res.end(readFileSync(new URL(file, dir)));
      });
    },
  };
}

export default defineConfig((): UserConfig => ({
  plugins: [
    translator(),
    vue(),
    tailwindcss(),
    {
      name: 'brand-title',
      transformIndexHtml: (html: string) => html.replace('%APP_NAME%', appName),
    },
  ],
  define: {
    __DEV__: isDev,
    __E2E__: isE2E,
    __APP_VERSION__: JSON.stringify(process.env.npm_package_version),
  },
  clearScreen: false,
  build: {
    chunkSizeWarningLimit: 1000,
  },
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: 'ws',
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ['**/src-tauri/**', '!**/src-tauri/tauri.conf.json', '**/coverage/**', '**/manifest/**', '**/test-results/**'],
    },
  },
}));
