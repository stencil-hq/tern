import { describe, expect, test } from 'bun:test';
import type { Key } from '@stencil-hq/tern';
import { editDraft, stepCursor, type Draft } from '../src/draft.ts';

function key(name: string, text?: string): Key {
   return { name, text, ctrl: false, alt: false, shift: false, meta: false } as Key;
}

describe('draft editing', () => {
   test('inserts text at the caret and moves it by code point', () => {
      const draft: Draft = { text: '', cursor: 0 };
      editDraft(draft, key('a', 'a'));
      editDraft(draft, key('b', 'b'));
      editDraft(draft, key('left'));
      editDraft(draft, key('c', 'c'));
      expect(draft).toEqual({ text: 'acb', cursor: 2 });
      editDraft(draft, key('home'));
      expect(draft.cursor).toBe(0);
      editDraft(draft, key('end'));
      expect(draft.cursor).toBe(3);
   });

   test('deletes around surrogate pairs without splitting them', () => {
      const emoji = '😀';
      expect(stepCursor(emoji, emoji.length, -1)).toBe(0);
      expect(stepCursor(emoji, 0, 1)).toBe(emoji.length);
      const draft: Draft = { text: `a${emoji}`, cursor: 1 + emoji.length };
      editDraft(draft, key('backspace'));
      expect(draft).toEqual({ text: 'a', cursor: 1 });
   });

   test('inserts a newline on Enter inside the helper', () => {
      const draft: Draft = { text: 'hi', cursor: 2 };
      editDraft(draft, key('enter'));
      expect(draft).toEqual({ text: 'hi\n', cursor: 3 });
   });
});
