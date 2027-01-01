import { describe, expect, test } from 'bun:test';
import { KeyDecoder, type Key } from '../src/index.js';

const encoder = new TextEncoder();

function decode(text: string): Key[] {
   const decoder = new KeyDecoder();
   return [...decoder.feed(encoder.encode(text)), ...decoder.flush()];
}

describe('KeyDecoder SS3 sequences', () => {
   test('decodes SS3 M (keypad Enter) as enter', () => {
      expect(decode('\x1bOM')).toEqual([
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
      ]);
      expect(decode('\x1bOM\x1bOM')).toEqual([
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
         { name: 'enter', shift: false, alt: false, ctrl: false, meta: false },
      ]);
   });

   test('applies alt and surrounding keys to SS3 M', () => {
      expect(decode('\x1b\x1bOMa')).toEqual([
         { name: 'enter', shift: false, alt: true, ctrl: false, meta: false },
         { name: 'a', text: 'a', shift: false, alt: false, ctrl: false, meta: false },
      ]);
   });

   test('keeps SS3 modifiers across reads without treating CSI M as Enter', () => {
      const bytes = encoder.encode('\x1bO1;5A\x1bO1;2R\x1bO1;3M\x1bO1;5:3M\x1b[1;5M\x1bO1;');
      for (let split = 0; split <= bytes.length; split++) {
         const d = new KeyDecoder();
         const first = d.feed(bytes.subarray(0, split));
         expect([...first, ...d.feed(bytes.subarray(split)), ...d.flush()]).toEqual([
            { name: 'up', shift: false, alt: false, ctrl: true, meta: false },
            { name: 'f3', shift: true, alt: false, ctrl: false, meta: false },
            { name: 'enter', shift: false, alt: true, ctrl: false, meta: false },
         ]);
      }
   });

   test('SS3 intermediates never dispatch Enter or consume the next key', () => {
      for (const seq of ['\x1bO M', '\x1bO1;5; M', '\x1bO1;5$A']) {
         const bytes = encoder.encode(seq + 'x');
         for (let split = 0; split <= bytes.length; split++) {
            const d = new KeyDecoder();
            const first = d.feed(bytes.subarray(0, split));
            expect([...first, ...d.feed(bytes.subarray(split)), ...d.flush()]).toEqual(decode('x'));
         }
      }
   });

   test('keeps other SS3 keys and CSI M unchanged', () => {
      expect(decode('\x1bOP')).toEqual([
         { name: 'f1', shift: false, alt: false, ctrl: false, meta: false },
      ]);
      expect(decode('\x1b[M')).toEqual([]);
   });
});
