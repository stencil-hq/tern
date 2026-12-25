import { expect, test } from 'bun:test';
import { mkdtempSync, mkdirSync, copyFileSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { Resvg } from '@resvg/resvg-js';

test('a theme refresh keeps ink clear of both folder outlines and leaves file glyphs alone', () => {
   const root = mkdtempSync(join(import.meta.dir, 'refresh-'));
   try {
      for (const path of ['tools/icons', 'lib/icons/svg', 'extensions'])
         mkdirSync(join(root, path), { recursive: true });
      for (const file of ['file-icons.ts', 'folder-badge.ts'])
         copyFileSync(join(import.meta.dir, file), join(root, 'tools/icons', file));
      const ids = [
         'file',
         'console',
         'shader',
         'folder',
         'folder-open',
         'folder-app',
         'folder-app-open',
      ];
      const theme = {
         file: 'file',
         folder: 'folder',
         folderExpanded: 'folder-open',
         folderNames: { apps: 'folder-app' },
         folderNamesExpanded: { apps: 'folder-app-open' },
         iconDefinitions: Object.fromEntries(ids.map(id => [id, { iconPath: 'icon.svg' }])),
      };
      writeFileSync(
         join(root, 'package.json'),
         JSON.stringify({
            name: 'celestial-icons',
            version: '1',
            contributes: { iconThemes: [{ path: 'theme.json' }] },
         })
      );
      writeFileSync(join(root, 'theme.json'), JSON.stringify(theme));
      writeFileSync(
         join(root, 'icon.svg'),
         '<svg viewBox="0 0 32 32"><path fill="#aaa" d="M2 6h28v20H2z"/><path fill="#111" d="M10 14h22v14H10z"/></svg>'
      );
      const result = Bun.spawnSync([
         process.execPath,
         join(root, 'tools/icons/file-icons.ts'),
         root,
         join(root, 'extensions'),
      ]);
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      const glyph = (id: string) =>
         readFileSync(join(root, 'lib/icons/svg/mi-' + id + '.svg'), 'utf8');
      const ink = (id: string) =>
         new Resvg(glyph(id), { fitTo: { mode: 'zoom', value: 8 } }).render().pixels;
      const alpha = (pixels: Buffer, x: number, y: number) => pixels[(y * 128 + x) * 4 + 3];
      for (const open of [false, true]) {
         const pixels = ink(open ? 'folder-app-open' : 'folder-app');
         expect(alpha(pixels, 88, 88)).toBe(255);
         expect(alpha(pixels, 51, 106)).toBe(0);
         expect(alpha(pixels, 114, 56)).toBe(0);
         expect(alpha(pixels, 14, 66)).toBe(255);
         expect(alpha(pixels, 40, 60)).toBe(open ? 255 : 0);
      }
      expect(alpha(ink('file'), 40, 60)).toBeGreaterThan(0);
   } finally {
      rmSync(root, { recursive: true, force: true });
   }
}, 30000);
