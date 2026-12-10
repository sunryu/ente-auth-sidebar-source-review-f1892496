import { copyFile, mkdir } from 'node:fs/promises';
import { build } from 'esbuild';

await mkdir('dist', { recursive: true });
await Promise.all([
  copyFile('src/index.html', 'dist/index.html'),
  copyFile('src/settings.html', 'dist/settings.html'),
  copyFile('src/settings.css', 'dist/settings.css'),
  build({
    entryPoints: ['src/isolation.ts', 'src/settings.ts'],
    outdir: 'dist',
    bundle: true,
    format: 'esm',
    target: 'es2022',
  }),
]);
