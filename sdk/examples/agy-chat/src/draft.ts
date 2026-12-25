import type { Key } from '@stencil-hq/tern';

/** The composer's text and UTF-16 caret offset. */
export interface Draft {
   text: string;
   cursor: number;
}

/** Moves a UTF-16 caret by one code point, without splitting a surrogate pair. */
export function stepCursor(text: string, cursor: number, direction: -1 | 1): number {
   if (direction === 1) {
      return Math.min(text.length, cursor + ((text.codePointAt(cursor) ?? 0) > 0xffff ? 2 : 1));
   }
   const low = text.charCodeAt(cursor - 1);
   const high = text.charCodeAt(cursor - 2);
   const pair = low >= 0xdc00 && low <= 0xdfff && high >= 0xd800 && high <= 0xdbff;
   return Math.max(0, cursor - (pair ? 2 : 1));
}

/** Applies one editing key to a draft; Enter submission and Escape belong to the chat loop. */
export function editDraft(draft: Draft, key: Key): void {
   const { text, cursor } = draft;
   if (key.name === 'backspace' && cursor > 0) {
      draft.cursor = stepCursor(text, cursor, -1);
      draft.text = text.slice(0, draft.cursor) + text.slice(cursor);
   } else if (key.name === 'delete') {
      draft.text = text.slice(0, cursor) + text.slice(stepCursor(text, cursor, 1));
   } else if (key.name === 'left') {
      draft.cursor = stepCursor(text, cursor, -1);
   } else if (key.name === 'right') {
      draft.cursor = stepCursor(text, cursor, 1);
   } else if (key.name === 'home' || (key.ctrl && key.name === 'a')) {
      draft.cursor = 0;
   } else if (key.name === 'end' || (key.ctrl && key.name === 'e')) {
      draft.cursor = text.length;
   } else {
      const inserted = key.name === 'enter' ? '\n' : key.text;
      if (inserted !== undefined) {
         draft.text = text.slice(0, cursor) + inserted + text.slice(cursor);
         draft.cursor += inserted.length;
      }
   }
}
