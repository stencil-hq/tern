import { window } from '@kit.ArkUI';
import { deviceInfo } from '@kit.BasicServicesKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import stencil from 'libentry.so';

function overlap(view: window.Rect, keyboard: window.Rect): number {
  const bottom = view.top + view.height;
  if (keyboard.left >= view.left + view.width || keyboard.left + keyboard.width <= view.left ||
    keyboard.top + keyboard.height < bottom) {
    return 0;
  }
  return Math.max(0, Math.min(view.height, bottom - keyboard.top));
}

export class KeyboardWindow {
  private main: window.Window;
  private unsubscribe: Array<() => void> = [];
  private closed: boolean = false;
  private watchingFocus: boolean;

  constructor(main: window.Window) {
    this.main = main;
    const focus = (state: window.WindowFocusState): void => {
      if (this.closed) {
        return;
      }
      if (deviceInfo.apiAvailable('26.0.1')) {
        stencil.windowFocus(state.isFocused);
        if (state.isFocused && state.focusChangeReason === window.FocusChangeReason.CLICK) {
          this.refreshKeyboard();
        }
      }
    };
    const lifecycle = (event: window.WindowEventType): void => {
      if (!this.closed && (event === window.WindowEventType.WINDOW_ACTIVE ||
        event === window.WindowEventType.WINDOW_INACTIVE)) {
        stencil.windowFocus(event === window.WindowEventType.WINDOW_ACTIVE);
      }
    };
    this.watchingFocus = false;
    if (deviceInfo.apiAvailable('26.0.1')) {
      this.watchingFocus = this.listen(() => main.onWindowFocusStateChange(focus),
        () => main.offWindowFocusStateChange(focus));
    }
    if (!this.watchingFocus) {
      this.watchingFocus = this.listen(() => main.on('windowEvent', lifecycle),
        () => main.off('windowEvent', lifecycle));
    }
    this.refreshFocus();
    const update = (): void => this.updateInsets();
    this.listen(() => main.on('avoidAreaChange', update), () => main.off('avoidAreaChange', update));
    this.listen(() => main.on('windowRectChange', update), () => main.off('windowRectChange', update));
    const show = (info: window.KeyboardInfo): void => this.begin(info, true);
    const hide = (info: window.KeyboardInfo): void => this.begin(info, false);
    const shown = (): void => this.refreshKeyboard(true);
    const hidden = (): void => this.refreshKeyboard(false);
    this.listen(() => main.on('keyboardWillShow', show), () => main.off('keyboardWillShow', show));
    this.listen(() => main.on('keyboardWillHide', hide), () => main.off('keyboardWillHide', hide));
    this.listen(() => main.on('keyboardDidShow', shown), () => main.off('keyboardDidShow', shown));
    this.listen(() => main.on('keyboardDidHide', hidden), () => main.off('keyboardDidHide', hidden));
  }

  private listen(on: () => void, off: () => void): boolean {
    try {
      on();
      this.unsubscribe.push(off);
      return true;
    } catch (error) {
      hilog.warn(0, 'Stencil', 'Window listener unavailable (%{public}d)', error.code);
      return false;
    }
  }

  updateInsets(): void {
    if (this.closed) {
      return;
    }
    try {
      const system = this.main.getWindowAvoidArea(window.AvoidAreaType.TYPE_SYSTEM);
      const cutout = this.main.getWindowAvoidArea(window.AvoidAreaType.TYPE_CUTOUT);
      const navigation = this.main.getWindowAvoidArea(window.AvoidAreaType.TYPE_NAVIGATION_INDICATOR);
      const keyboard = this.main.getWindowAvoidArea(window.AvoidAreaType.TYPE_KEYBOARD);
      stencil.insets(
        Math.max(system.leftRect.width, cutout.leftRect.width, navigation.leftRect.width),
        Math.max(system.topRect.height, cutout.topRect.height, navigation.topRect.height),
        Math.max(system.rightRect.width, cutout.rightRect.width, navigation.rightRect.width),
        Math.max(system.bottomRect.height, cutout.bottomRect.height, navigation.bottomRect.height),
        keyboard.bottomRect.height
      );
    } catch (error) {
      hilog.warn(0, 'Stencil', 'Cannot read safe area (%{public}d)', error.code);
    }
  }

  refreshFocus(): void {
    try {
      stencil.windowFocus(!this.watchingFocus || this.main.isFocused());
    } catch (error) {
      stencil.windowFocus(true);
    }
  }

  private refreshKeyboard(showing?: boolean): void {
    if (this.closed) {
      return;
    }
    try {
      const height = this.main.getWindowAvoidArea(window.AvoidAreaType.TYPE_KEYBOARD).bottomRect.height;
      stencil.keyboardEnd(showing ?? (height > 0), height);
    } catch (error) {
      hilog.warn(0, 'Stencil', 'Cannot read keyboard area (%{public}d)', error.code);
    }
  }

  private begin(info: window.KeyboardInfo, showing: boolean): void {
    if (this.closed) {
      return;
    }
    try {
      const view = this.main.getWindowProperties().windowRect;
      const start = overlap(view, info.beginRect);
      const end = showing ? overlap(view, info.endRect) : 0;
      const config = info.config;
      const param: number[] = config?.param ?? [];
      const duration = info.animated === false ? 0 : (config?.duration ?? 250);
      stencil.keyboard(start, end, duration, info.animated === false ? 0 : (config?.curve ?? -1),
        param[0] ?? 0, param[1] ?? 0, param[2] ?? 0, param[3] ?? 0);
    } catch (error) {
      hilog.warn(0, 'Stencil', 'Cannot read keyboard motion (%{public}d)', error.code);
    }
  }

  close(): void {
    this.closed = true;
    stencil.windowFocus(false);
    for (const off of this.unsubscribe) {
      try {
        off();
      } catch (error) {
        hilog.warn(0, 'Stencil', 'Window listener unavailable (%{public}d)', error.code);
      }
    }
    this.unsubscribe = [];
  }
}

export function dispatchKey(event: KeyEvent): boolean {
  if (event.keySource !== KeySource.Keyboard ||
    (event.type !== KeyType.Down && event.type !== KeyType.Up && event.type !== KeyType.CANCEL)) {
    return false;
  }
  let modifiers: number = 0;
  try {
    const ctrl = event.getModifierKeyState?.(['Ctrl']);
    if (event.type === KeyType.Down && ctrl === undefined) {
      return false;
    }
    modifiers = (ctrl ? 1 : 0) |
      (event.getModifierKeyState?.(['Shift']) ? 2 : 0) |
      (event.getModifierKeyState?.(['Alt']) ? 4 : 0) | (event.metaKey === 1 ? 8 : 0);
  } catch (error) {
    if (event.type === KeyType.Down) {
      return false;
    }
  }
  return stencil.key(event.deviceId, event.keyCode, event.type === KeyType.Down, modifiers,
    event.unicode ?? 0, event.isCapsLockOn ?? false, event.isNumLockOn ?? true);
}
