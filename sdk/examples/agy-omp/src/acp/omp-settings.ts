import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import {
   type AcpConfigOption,
   type AcpConfigSelectGroup,
   type AcpConfigSelectOption,
   type AcpSessionMode,
   flattenConfigOptions,
} from './types.ts';

export const LEGACY_OMP_SETTINGS_PATH = join(homedir(), '.agy-omp-settings.json');

export function resolveOmpSettingsPath(
   env: Record<string, string | undefined> = process.env,
   home = homedir()
): string {
   const xdg = env.XDG_CONFIG_HOME?.trim();
   const baseDir = xdg && xdg.length > 0 ? xdg : join(home, '.config');
   return join(baseDir, 'agy-omp', 'settings.json');
}

export const DEFAULT_OMP_SETTINGS_PATH = resolveOmpSettingsPath();

export const YOLO_MODE_ID = 'yolo';
export const YOLO_MODE_LABEL = 'YOLO';
export const YOLO_MODE_DESCRIPTION = 'Auto-approve all tool permission requests without prompting';

interface JsonReadResult {
   exists: boolean;
   ok: boolean;
   value?: Record<string, unknown>;
   error?: string;
}

function readJsonObjectChecked(filePath: string): JsonReadResult {
   if (!existsSync(filePath)) return { exists: false, ok: true };
   let raw: string;
   try {
      raw = readFileSync(filePath, 'utf8');
   } catch (err) {
      return { exists: true, ok: false, error: err instanceof Error ? err.message : String(err) };
   }
   try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
         return { exists: true, ok: true, value: parsed as Record<string, unknown> };
      }
      return { exists: true, ok: false, error: 'Settings file must contain a JSON object' };
   } catch (err) {
      return { exists: true, ok: false, error: err instanceof Error ? err.message : String(err) };
   }
}

function readSettingsChecked(
   filePath?: string,
   legacyFilePath?: string
):
   | { ok: true; value: Record<string, unknown> }
   | { ok: false; error: string; value?: Record<string, unknown> } {
   const target = filePath ?? resolveOmpSettingsPath();
   const targetRead = readJsonObjectChecked(target);
   if (targetRead.exists) {
      if (!targetRead.ok) {
         return {
            ok: false,
            error: `Cannot read ${target}: ${targetRead.error ?? 'invalid JSON'}`,
         };
      }
      return { ok: true, value: targetRead.value ?? {} };
   }

   const fallback = filePath ? legacyFilePath : (legacyFilePath ?? LEGACY_OMP_SETTINGS_PATH);
   if (fallback && fallback !== target) {
      const legacyRead = readJsonObjectChecked(fallback);
      if (legacyRead.exists) {
         if (!legacyRead.ok) {
            return {
               ok: false,
               error: `Cannot read legacy ${fallback}: ${legacyRead.error ?? 'invalid JSON'}`,
            };
         }
         return { ok: true, value: legacyRead.value ?? {} };
      }
   }

   return { ok: true, value: {} };
}

/**
 * Reads `${XDG_CONFIG_HOME:-~/.config}/agy-omp/settings.json` safely,
 * falling back to legacy `~/.agy-omp-settings.json` before migration.
 */
export function readOmpSettings(
   filePath?: string,
   legacyFilePath?: string
): Record<string, unknown> {
   const res = readSettingsChecked(filePath, legacyFilePath);
   return res.ok ? res.value : {};
}

/**
 * Atomically merges `patch` into `${XDG_CONFIG_HOME:-~/.config}/agy-omp/settings.json`
 * while preserving all unrelated fields (and migrating legacy `~/.agy-omp-settings.json` on first write).
 * Refuses to overwrite an unreadable or malformed settings file.
 */
export function updateOmpSettings(
   patch: Record<string, unknown>,
   filePath?: string,
   legacyFilePath?: string
): { ok: boolean; error?: string; settings: Record<string, unknown> } {
   const target = filePath ?? resolveOmpSettingsPath();
   const checked = readSettingsChecked(filePath, legacyFilePath);
   if (!checked.ok) {
      return { ok: false, error: checked.error ?? 'Cannot read settings', settings: {} };
   }
   const current = checked.value;
   const next: Record<string, unknown> = { ...current };

   for (const [key, value] of Object.entries(patch)) {
      if (value !== undefined) {
         next[key] = value;
      }
   }

   try {
      const dir = dirname(target);
      if (!existsSync(dir)) {
         mkdirSync(dir, { recursive: true });
      }
      const tmp = `${target}.tmp.${process.pid}.${Date.now()}`;
      writeFileSync(tmp, `${JSON.stringify(next, null, 2)}\n`, 'utf8');
      renameSync(tmp, target);
      return { ok: true, settings: next };
   } catch (err) {
      return {
         ok: false,
         error: err instanceof Error ? err.message : String(err),
         settings: next,
      };
   }
}

/**
 * Reads the persisted `defaultMode` from `${XDG_CONFIG_HOME:-~/.config}/agy-omp/settings.json`
 * (or legacy `~/.agy-omp-settings.json`), if present.
 */
export function readSavedMode(filePath?: string, legacyFilePath?: string): string | undefined {
   const raw = readOmpSettings(filePath, legacyFilePath).defaultMode;
   if (typeof raw !== 'string') return undefined;
   const trimmed = raw.trim();
   return trimmed.length > 0 ? trimmed : undefined;
}

/**
 * Persists `defaultMode` atomically to `${XDG_CONFIG_HOME:-~/.config}/agy-omp/settings.json`.
 */
export function saveDefaultMode(
   modeId: string,
   filePath?: string,
   legacyFilePath?: string
): { ok: boolean; error?: string; settings: Record<string, unknown> } {
   const clean = modeId.trim();
   if (!clean) {
      return {
         ok: false,
         error: 'Mode ID cannot be empty',
         settings: readOmpSettings(filePath, legacyFilePath),
      };
   }
   return updateOmpSettings({ defaultMode: clean }, filePath, legacyFilePath);
}

export function isYoloModeId(modeId?: string | null): boolean {
   return modeId?.trim().toLowerCase() === YOLO_MODE_ID;
}

export function isModeConfigOption(opt: AcpConfigOption): boolean {
   return opt.category === 'mode' || (/^mode$/i.test(opt.id) && opt.type === 'select');
}

export function isModelConfigOption(opt: AcpConfigOption): boolean {
   return opt.category === 'model' || (/model/i.test(opt.id) && opt.type === 'select');
}

function collectAdvertisedModeEntries(
   configOptions: AcpConfigOption[],
   availableModes?: AcpSessionMode[] | null
): Array<{ id: string; name: string }> {
   const modeOpt = configOptions.find(isModeConfigOption);
   if (modeOpt && modeOpt.type === 'select') {
      const flat = flattenConfigOptions(modeOpt.options);
      if (flat.length > 0) {
         return flat.map(o => ({ id: o.value, name: o.name }));
      }
   }
   if (availableModes && availableModes.length > 0) {
      return availableModes.map(m => ({ id: m.id, name: m.name }));
   }
   return [];
}

/**
 * Picks the most permissive native ACP execution mode to pair with virtual YOLO mode
 * (`auto` > `accept-edits` > `default` > any non-`plan` mode).
 */
export function resolveYoloBackingMode(
   configOptions: AcpConfigOption[],
   availableModes?: AcpSessionMode[] | null
): string | null {
   const ids = collectAdvertisedModeEntries(configOptions, availableModes)
      .map(m => m.id)
      .filter(id => !isYoloModeId(id));

   if (ids.length === 0) return null;

   return (
      ids.find(id => id.toLowerCase() === 'auto') ??
      ids.find(id => id.toLowerCase() === 'accept-edits') ??
      ids.find(id => id.toLowerCase() === 'default') ??
      ids.find(id => id.toLowerCase() !== 'plan') ??
      null
   );
}

/**
 * Resolves a mode ID or display label (case-insensitive) into its canonical ACP mode ID or `"yolo"`.
 */
export function resolveCanonicalModeId(
   input: string,
   configOptions: AcpConfigOption[],
   availableModes?: AcpSessionMode[] | null
): string {
   const trimmed = input.trim();
   if (!trimmed) return '';
   if (isYoloModeId(trimmed)) return YOLO_MODE_ID;

   const low = trimmed.toLowerCase();
   const entries = collectAdvertisedModeEntries(configOptions, availableModes);
   const match = entries.find(m => m.id.toLowerCase() === low || m.name.toLowerCase() === low);
   return match ? match.id : trimmed;
}

/**
 * Returns a fresh copy of `options` with the virtual YOLO mode appended if absent.
 */
export function ensureYoloInSelectOptions(
   options?: Array<AcpConfigSelectOption | AcpConfigSelectGroup>
): Array<AcpConfigSelectOption | AcpConfigSelectGroup> {
   const copy = options ? [...options] : [];
   const flat = flattenConfigOptions(copy);
   if (flat.some(o => isYoloModeId(o.value))) {
      return copy;
   }
   copy.push({
      value: YOLO_MODE_ID,
      name: YOLO_MODE_LABEL,
      description: YOLO_MODE_DESCRIPTION,
   });
   return copy;
}
