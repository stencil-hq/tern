import { KeyboardAvoidMode } from '@kit.ArkUI';
import { dispatchKey } from '../keyboard';
import stencil from 'libentry.so';

@Entry
@Component
struct Index {
  aboutToAppear(): void {
    this.getUIContext().setKeyboardAvoidMode(KeyboardAvoidMode.NONE);
  }

  onBackPress(): boolean {
    return stencil.back();
  }

  build() {
    Stack() {
      XComponent({ id: 'stencil', type: XComponentType.SURFACE, libraryname: 'entry' })
        .width('100%')
        .height('100%')
        .focusable(true)
        .defaultFocus(true)
    }
      .width('100%')
      .height('100%')
      .onKeyEventDispatch(dispatchKey)
      .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT])
  }
}
