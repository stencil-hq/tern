export function init(filesDir: string, cacheDir: string, onFailure: () => void): void;
export function unbind(): void;
export function config(density: number, fontScale: number, dark: boolean): void;
export function foreground(active: boolean): void;
export function insets(left: number, top: number, right: number, bottom: number, keyboard: number): void;
export function back(): boolean;
export function lowMemory(): void;
export function locale(language: string, clock24: boolean): void;
export function windowFocus(focused: boolean): void;
export function keyboard(start: number, end: number, duration: number, curve: number,
  a: number, b: number, c: number, d: number): void;
export function keyboardEnd(showing: boolean, height: number): void;
export function key(device: number, code: number, down: boolean, modifiers: number,
  unicode: number, caps: boolean, num: boolean): boolean;
