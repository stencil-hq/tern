import {
   closeSync,
   existsSync,
   mkdirSync,
   openSync,
   readFileSync,
   renameSync,
   statSync,
   unlinkSync,
   writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import type { AcpConfigOption, AcpLegacyModel } from './types.ts';
import { flattenConfigOptions } from './types.ts';

/** Normalized planner/executor pair used by the OMP-style Orchestrator UI. */
export interface AgyOrchestratorConfig {
   planner: string;
   executor: string;
}

/** Shape of `~/.gemini/antigravity-cli/settings.json` fields used by agy-omp. */
export interface AgyCliSettings {
   model?: string;
   orchestrator?: {
      planner?: string | { model?: string; effort?: string };
      executor?: string | { model?: string; effort?: string };
      [key: string]: unknown;
   };
   [key: string]: unknown;
}

export interface OrchestratorPreset {
   id: string;
   label: string;
   detail: string;
   orchestratorModelId: string;
   planner: string;
   executor: string;
}

export const DEFAULT_AGY_SETTINGS_PATH = join(
   homedir(),
   '.gemini',
   'antigravity-cli',
   'settings.json'
);

export const ORCHESTRATOR_PRESETS: OrchestratorPreset[] = [
   {
      id: 'neon-balanced',
      label: 'Neon High → Hydrogen High',
      detail: 'Fast balanced Orchestrator (Neon planner + Hydrogen worker)',
      orchestratorModelId: 'gemini-pro-orchestrator-neon',
      planner: 'Gemini 4 Neon (High)',
      executor: 'Gemini 4 Hydrogen (High)',
   },
   {
      id: 'neon-max',
      label: 'Neon High → Neon High',
      detail: 'Max-quality Neon Orchestrator (Neon planner + Neon worker)',
      orchestratorModelId: 'gemini-pro-orchestrator-neon',
      planner: 'Gemini 4 Neon (High)',
      executor: 'Gemini 4 Neon (High)',
   },
   {
      id: 'neon-deep',
      label: 'Neon XHigh → Neon High',
      detail: 'Deep planning Neon Orchestrator (Neon XHigh planner + Neon High worker)',
      orchestratorModelId: 'gemini-pro-orchestrator-neon',
      planner: 'Gemini 4 Neon (XHigh)',
      executor: 'Gemini 4 Neon (High)',
   },
   {
      id: 'carbon-balanced',
      label: 'Carbon High → Hydrogen High',
      detail: 'Balanced Carbon Orchestrator (Carbon planner + Hydrogen worker)',
      orchestratorModelId: 'gemini-pro-orchestrator',
      planner: 'Gemini 4 Carbon (High)',
      executor: 'Gemini 4 Hydrogen (High)',
   },
   {
      id: 'carbon-max',
      label: 'Carbon High → Carbon High',
      detail: 'Max-quality Carbon Orchestrator (Carbon planner + Carbon worker)',
      orchestratorModelId: 'gemini-pro-orchestrator',
      planner: 'Gemini 4 Carbon (High)',
      executor: 'Gemini 4 Carbon (High)',
   },
   {
      id: 'carbon-neon',
      label: 'Carbon High → Neon High',
      detail: 'Hybrid Orchestrator (Carbon planner + Neon worker)',
      orchestratorModelId: 'gemini-pro-orchestrator',
      planner: 'Gemini 4 Carbon (High)',
      executor: 'Gemini 4 Neon (High)',
   },
];

export const FALLBACK_WORKER_MODELS: string[] = [
   'Gemini 4 Neon (High)',
   'Gemini 4 Neon (XHigh)',
   'Gemini 4 Neon (Medium)',
   'Gemini 4 Neon (Low)',
   'Gemini 4 Carbon (High)',
   'Gemini 4 Carbon (Medium)',
   'Gemini 4 Carbon (Low)',
   'Gemini 4 Hydrogen (High)',
   'Gemini 4 Hydrogen (XHigh)',
   'Gemini 4 Hydrogen (Medium)',
   'Gemini 4 Hydrogen (Low)',
   'Claude Opus 5.5 (High)',
   'Claude Opus 5.5 (Medium)',
   'Claude Opus 5.5 (Low)',
   'Claude Sonnet 5.5 (High)',
   'Claude Sonnet 5.5 (Medium)',
   'Claude Sonnet 5.5 (Low)',
];

export function isOrchestratorModelId(valueOrName: string | null | undefined): boolean {
   if (!valueOrName) return false;
   return /orchestrator/i.test(valueOrName);
}

export function normalizeRoleModelValue(
   raw: string | { model?: string; effort?: string } | undefined,
   fallback: string
): string {
   if (!raw) return fallback;
   if (typeof raw === 'string') {
      return raw.trim() || fallback;
   }
   const m = raw.model?.trim();
   if (!m) return fallback;
   const eff = raw.effort?.trim();
   return eff ? `${m} (${capitalize(eff)})` : m;
}

export function readAgyCliSettings(filePath = DEFAULT_AGY_SETTINGS_PATH): AgyCliSettings {
   let raw: string;
   try {
      raw = readFileSync(filePath, 'utf8');
   } catch (err) {
      if ((err as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') return {};
      throw err;
   }
   const parsed = JSON.parse(raw);
   if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      throw new Error(`Invalid Antigravity CLI settings in ${filePath}: expected a JSON object.`);
   }
   return parsed as AgyCliSettings;
}

function orchestratorConfigFromSettings(settings: AgyCliSettings): AgyOrchestratorConfig {
   const orch = settings.orchestrator;
   return {
      planner: normalizeRoleModelValue(orch?.planner, 'Gemini 4 Neon (High)'),
      executor: normalizeRoleModelValue(orch?.executor, 'Gemini 4 Hydrogen (High)'),
   };
}

export function readOrchestratorConfig(
   filePath = DEFAULT_AGY_SETTINGS_PATH
): AgyOrchestratorConfig {
   return orchestratorConfigFromSettings(readAgyCliSettings(filePath));
}

export function defaultOrchestratorConfig(): AgyOrchestratorConfig {
   return orchestratorConfigFromSettings({});
}

function sleepSync(ms: number): void {
   const wait = new Int32Array(new SharedArrayBuffer(4));
   Atomics.wait(wait, 0, 0, ms);
}

function acquireSettingsLock(lockPath: string, timeoutMs = 2_000): (() => void) | null {
   const startedAt = Date.now();
   while (true) {
      try {
         const fd = openSync(lockPath, 'wx');
         writeFileSync(fd, `${process.pid}\n`, 'utf8');
         closeSync(fd);
         return () => {
            try {
               unlinkSync(lockPath);
            } catch {
               // lock already removed
            }
         };
      } catch (err) {
         const code = (err as NodeJS.ErrnoException | undefined)?.code;
         if (code !== 'EEXIST') return null;
         try {
            const ageMs = Date.now() - statSync(lockPath).mtimeMs;
            if (ageMs > 30_000) unlinkSync(lockPath);
         } catch {
            // lock vanished or cannot be inspected; retry
         }
         if (Date.now() - startedAt >= timeoutMs) return null;
         sleepSync(10);
      }
   }
}

function mergeOrchestratorPatch(
   current: AgyCliSettings,
   patch: Partial<AgyOrchestratorConfig>
): NonNullable<AgyCliSettings['orchestrator']> {
   const raw = current.orchestrator;
   const existing: NonNullable<AgyCliSettings['orchestrator']> =
      raw && typeof raw === 'object' && !Array.isArray(raw) ? { ...raw } : {};
   if (patch.planner !== undefined) existing.planner = patch.planner;
   if (patch.executor !== undefined) existing.executor = patch.executor;
   return existing;
}

/**
 * Explicit global-default update for `~/.gemini/antigravity-cli/settings.json`.
 *
 * Writes are serialized with a sibling lock file and re-read the on-disk file
 * under that lock so concurrent agy-omp panes merge rather than overwrite each
 * other. Unrelated top-level keys and untouched Orchestrator fields are
 * preserved. Session-only model/mode choices should stay session-local instead
 * of calling this function.
 */
export function updateAgyCliSettings(
   patch: {
      model?: string;
      orchestrator?: Partial<AgyOrchestratorConfig>;
   },
   filePath = DEFAULT_AGY_SETTINGS_PATH
): { ok: boolean; error?: string; settings: AgyCliSettings } {
   let release: (() => void) | null = null;
   try {
      const dir = dirname(filePath);
      if (!existsSync(dir)) {
         mkdirSync(dir, { recursive: true });
      }
      const lockPath = `${filePath}.lock`;
      release = acquireSettingsLock(lockPath);
      if (!release) {
         return {
            ok: false,
            error: `Timed out waiting for settings lock ${lockPath}`,
            settings: {},
         };
      }

      const current = readAgyCliSettings(filePath);
      const next: AgyCliSettings = { ...current };

      if (patch.model !== undefined) {
         next.model = patch.model;
      }

      if (patch.orchestrator) {
         next.orchestrator = mergeOrchestratorPatch(current, patch.orchestrator);
      }

      const tmp = `${filePath}.tmp.${process.pid}.${Date.now()}.${Math.random().toString(16).slice(2)}`;
      writeFileSync(tmp, `${JSON.stringify(next, null, 2)}\n`, 'utf8');
      renameSync(tmp, filePath);
      return { ok: true, settings: next };
   } catch (err) {
      return {
         ok: false,
         error: err instanceof Error ? err.message : String(err),
         settings: {},
      };
   } finally {
      release?.();
   }
}

/**
 * Extracts all non-orchestrator worker/planner candidate models from ACP's `models.availableModels`.
 */
export function getOrchestratorWorkerCandidates(
   legacyModels?: AcpLegacyModel[] | null
): Array<{ id: string; name: string; group: string }> {
   const source =
      legacyModels && legacyModels.length > 0
         ? legacyModels.filter(
              m => !isOrchestratorModelId(m.modelId) && !isOrchestratorModelId(m.name)
           )
         : FALLBACK_WORKER_MODELS.map(name => ({ modelId: displayNameToLegacyId(name), name }));

   return source.map(m => ({
      id: m.name,
      name: m.name,
      group: classifyModelGroup(m.name),
   }));
}

export function classifyModelGroup(modelNameOrId: string): string {
   const low = modelNameOrId.toLowerCase();
   if (low.includes('orchestrator')) return 'Orchestrator';
   if (low.includes('gemini')) return 'Gemini 4';
   if (low.includes('claude')) return 'Claude';
   return 'Other';
}

/**
 * Resolves a saved model name or ID (e.g. "Orchestrator (Neon)" or "Gemini 4 Neon (High)"
 * or "gemini-pro-orchestrator-neon") into ACP config option values (`model` + optional `thought_level`).
 */
export function resolveAcpModelTarget(
   input: string,
   configOptions: AcpConfigOption[],
   legacyModels?: AcpLegacyModel[] | null
): { modelValue?: string; thoughtLevel?: string; legacyModelId?: string } {
   const trimmed = input.trim();
   if (!trimmed) return {};
   const low = trimmed.toLowerCase();

   const modelOpt =
      configOptions.find(o => o.category === 'model') ??
      configOptions.find(o => /model/i.test(o.id) && o.type === 'select');
   const effortOpt =
      configOptions.find(o => o.category === 'thought_level') ??
      configOptions.find(o => /(effort|thought|reason)/i.test(o.id) && o.type === 'select');

   const flatModels = modelOpt ? flattenConfigOptions(modelOpt.options) : [];
   const flatEfforts = effortOpt ? flattenConfigOptions(effortOpt.options) : [];

   // 1. Direct exact match against ACP config option value or display name
   const exactCfg = flatModels.find(
      o => o.value.toLowerCase() === low || o.name.toLowerCase() === low
   );
   if (exactCfg) {
      return { modelValue: exactCfg.value };
   }

   // 2. Match against legacyModels (e.g. "Gemini 4 Neon (High)" or "gemini-4-neon-high")
   const legacyMatch = legacyModels?.find(
      m => m.name.toLowerCase() === low || m.modelId.toLowerCase() === low
   );

   // Extract trailing effort suffix from display name or id: "(High)", "-xhigh", etc.
   const nameToParse = legacyMatch?.name ?? trimmed;
   const effortNameMatch = /\((none|low|medium|high|xhigh|extra|max)\)\s*$/i.exec(nameToParse);
   const idToParse = legacyMatch?.modelId ?? trimmed;
   const effortIdMatch = /-(none|low|medium|high|xhigh|max)$/i.exec(idToParse);

   const rawEffort = (effortNameMatch?.[1] ?? effortIdMatch?.[1])?.toLowerCase();
   const normalizedEffort = rawEffort === 'extra' ? 'xhigh' : rawEffort;

   const baseName = nameToParse
      .replace(/\s*\((none|low|medium|high|xhigh|extra|max)\)\s*$/i, '')
      .trim()
      .toLowerCase();
   const baseId = idToParse
      .replace(/-(none|low|medium|high|xhigh|max)$/i, '')
      .trim()
      .toLowerCase();

   const matchedCfg = flatModels.find(
      o => o.value.toLowerCase() === baseId || o.name.toLowerCase() === baseName
   );
   const modelResolved = Boolean(matchedCfg || legacyMatch);

   const matchedEffort =
      normalizedEffort && modelResolved
         ? flatEfforts.find(
              e =>
                 e.value.toLowerCase() === normalizedEffort ||
                 e.name.toLowerCase() === normalizedEffort
           )?.value
         : undefined;

   return {
      ...(matchedCfg ? { modelValue: matchedCfg.value } : {}),
      ...(matchedEffort ? { thoughtLevel: matchedEffort } : {}),
      ...(legacyMatch ? { legacyModelId: legacyMatch.modelId } : {}),
   };
}

export interface ModelRestorePlan {
   modelConfigId: string;
   modelValue?: string;
   effortConfigId?: string;
   thoughtLevel?: string;
}

/**
 * Computes which ACP `model` and/or `thought_level` config options need to be updated
 * after `session/new`, `session/load`, or `session/resume` to match `savedModel`.
 */
export function computeModelRestorePlan(
   savedModel: string | undefined,
   configOptions: AcpConfigOption[],
   legacyModels?: AcpLegacyModel[] | null
): ModelRestorePlan | null {
   const trimmed = savedModel?.trim();
   if (!trimmed) return null;

   const resolved = resolveAcpModelTarget(trimmed, configOptions, legacyModels);
   const modelOpt =
      configOptions.find(o => o.category === 'model') ??
      configOptions.find(o => /model/i.test(o.id) && o.type === 'select');
   const effortOpt =
      configOptions.find(o => o.category === 'thought_level') ??
      configOptions.find(o => /(effort|thought|reason)/i.test(o.id) && o.type === 'select');

   if (!resolved.modelValue || !modelOpt) {
      return null;
   }

   const needsModel = resolved.modelValue !== String(modelOpt.currentValue ?? '');
   const needsEffort = Boolean(
      resolved.thoughtLevel &&
      effortOpt &&
      resolved.thoughtLevel !== String(effortOpt.currentValue ?? '')
   );

   if (!needsModel && !needsEffort) {
      return null;
   }

   return {
      modelConfigId: modelOpt.id ?? 'model',
      ...(needsModel ? { modelValue: resolved.modelValue } : {}),
      ...(needsEffort && effortOpt
         ? { effortConfigId: effortOpt.id, thoughtLevel: resolved.thoughtLevel }
         : {}),
   };
}

/**
 * Formats a display name for saving to `~/.gemini/antigravity-cli/settings.json`'s `"model"` field.
 */
export function formatAgySettingsModelName(modelLabel: string, effortLabel: string | null): string {
   const clean = modelLabel.trim();
   if (!clean) return clean;
   if (isOrchestratorModelId(clean) || /\([^)]+\)\s*$/.test(clean)) {
      return clean;
   }
   if (!effortLabel) return clean;
   const normalized = effortLabel.toLowerCase() === 'extra' ? 'XHigh' : capitalize(effortLabel);
   return `${clean} (${normalized})`;
}

/**
 * Shortens model display names for the compact OMP composer bar chip.
 * e.g. "Gemini 4 Neon (High)" -> "Neon H", "Gemini 4 Hydrogen (Medium)" -> "Hydrogen M"
 */
export function formatShortModelName(name: string): string {
   const effortMatch = /\((none|low|medium|high|xhigh|extra|max)\)\s*$/i.exec(name);
   const effRaw = effortMatch?.[1]?.toLowerCase();
   const effTag =
      effRaw === 'xhigh' || effRaw === 'extra'
         ? 'XH'
         : effRaw === 'high'
           ? 'H'
           : effRaw === 'medium'
             ? 'M'
             : effRaw === 'low'
               ? 'L'
               : effRaw
                 ? effRaw.toUpperCase()
                 : '';

   const base = name
      .replace(/\s*\((none|low|medium|high|xhigh|extra|max)\)\s*$/i, '')
      .replace(/^Gemini\s+4\s+/i, '')
      .replace(/^Claude\s+/i, '')
      .trim();

   return effTag ? `${base} ${effTag}` : base;
}

export function formatOrchestratorSummary(orch: AgyOrchestratorConfig): string {
   return `${formatShortModelName(orch.planner)} → ${formatShortModelName(orch.executor)}`;
}

export function matchOrchestratorPreset(
   modelIdOrName: string,
   orch: AgyOrchestratorConfig
): OrchestratorPreset | undefined {
   return ORCHESTRATOR_PRESETS.find(
      p =>
         p.planner.toLowerCase() === orch.planner.toLowerCase() &&
         p.executor.toLowerCase() === orch.executor.toLowerCase() &&
         (modelIdOrName.toLowerCase() === p.orchestratorModelId ||
            isOrchestratorModelId(modelIdOrName))
   );
}

function displayNameToLegacyId(name: string): string {
   return name.toLowerCase().replace(/[()]/g, '').replace(/\./g, '-').replace(/\s+/g, '-');
}

function capitalize(s: string): string {
   return s ? s[0]!.toUpperCase() + s.slice(1) : s;
}
