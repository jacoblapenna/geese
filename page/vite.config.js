import { readFileSync } from 'node:fs';
import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// The brand's own files, as `cargo xtask brand` writes them: the page
// shows the same mark and never a copy that could drift.
const brand = ['favicon.svg', 'lockup-dark.svg', 'lockup-light.svg'];
const fromBrand = {
  name: 'geese-brand',
  generateBundle() {
    for (const fileName of brand) {
      const source = readFileSync(new URL(`../brand/${fileName}`, import.meta.url));
      this.emitFile({ type: 'asset', fileName, source });
    }
  },
};

// Built into the crate, where the binary embeds it. The names are fixed,
// because each file is named in `dashboard.rs`.
export default defineConfig({
  plugins: [
    svelte({
      // a warning from the compiler (an unlabelled control, an unused
      // style) fails the build: it is fixed, never shipped
      onwarn(warning) {
        throw new Error(`${warning.filename ?? ''}: ${warning.message}`);
      },
    }),
    fromBrand,
  ],
  base: './',
  publicDir: false,
  build: {
    outDir: '../crates/geese/page',
    emptyOutDir: true,
    target: 'es2022',
    modulePreload: false,
    rollupOptions: {
      output: {
        entryFileNames: 'app.js',
        assetFileNames: (asset) => (asset.names?.[0]?.endsWith('.css') ? 'app.css' : '[name][extname]'),
        codeSplitting: false,
      },
    },
  },
});
