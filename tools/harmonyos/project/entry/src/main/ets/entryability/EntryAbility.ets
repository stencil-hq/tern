import { AbilityConstant, Configuration, ConfigurationConstant, UIAbility } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { i18n } from '@kit.LocalizationKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { KeyboardWindow } from '../keyboard';
import stencil from 'libentry.so';

export default class EntryAbility extends UIAbility {
  private keyboard?: KeyboardWindow;
  private main?: window.Window;

  onCreate(): void {
    stencil.locale(i18n.System.getSystemLanguage(), i18n.System.is24HourClock());
    stencil.init(this.context.filesDir, this.context.cacheDir, () => this.closeFailedWindow());
  }

  onDestroy(): void {
    stencil.unbind();
  }

  onWindowStageCreate(stage: window.WindowStage): void {
    try {
      const main = stage.getMainWindowSync();
      this.main = main;
      main.setImmersiveModeEnabledState(true);
      this.onConfigurationUpdate(this.context.config);
      this.keyboard = new KeyboardWindow(main);
      this.keyboard.updateInsets();
      stage.loadContent('pages/Index').catch(() => {
        if (this.main === main) {
          this.closeFailedWindow();
        }
      });
    } catch (error) {
      this.closeFailedWindow();
    }
  }

  private closeFailedWindow(): void {
    hilog.error(0, 'Stencil', 'Cannot open the XComponent window');
    this.context.terminateSelf().catch(() => {
      hilog.error(0, 'Stencil', 'Cannot close failed ability');
    });
  }

  async onConfigurationUpdate(config: Configuration): Promise<void> {
    const main = this.main;
    if (!main) {
      return;
    }
    const dark = config.colorMode === ConfigurationConstant.ColorMode.COLOR_MODE_DARK;
    try {
      const scale = main.getWindowDensityInfo().systemDensity;
      stencil.config(scale > 0 ? scale : 1, config.fontSizeScale ?? 1, dark);
      await main.setWindowSystemBarProperties({ isStatusBarLightIcon: dark, isNavigationBarLightIcon: dark });
    } catch (error) {
      hilog.warn(0, 'Stencil', 'Cannot apply window configuration (%{public}d)', error.code);
    }
  }

  onWindowStageDestroy(): void {
    this.keyboard?.close();
    this.keyboard = undefined;
    this.main = undefined;
  }

  onMemoryLevel(level: AbilityConstant.MemoryLevel): void {
    switch (level) {
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_LOW:
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_CRITICAL:
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_BACKGROUND_LOW:
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_BACKGROUND_CRITICAL:
        stencil.lowMemory();
        break;
    }
  }

  onForeground(): void {
    this.keyboard?.updateInsets();
    this.keyboard?.refreshFocus();
    stencil.foreground(true);
  }

  onBackground(): void {
    stencil.foreground(false);
  }
}
