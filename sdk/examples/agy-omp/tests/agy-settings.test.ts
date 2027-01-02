import { afterEach, describe, expect, test } from 'bun:test';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
   computeModelRestorePlan,
   formatAgySettingsModelName,
   formatOrchestratorSummary,
   formatShortModelName,
   getOrchestratorWorkerCandidates,
   isOrchestratorModelId,
   readOrchestratorConfig,
   resolveAcpModelTarget,
   updateAgyCliSettings,
} from '../src/acp/agy-settings.ts';
import type { AcpConfigOption, AcpLegacyModel } from '../src/acp/types.ts';

const tempDirs: string[] = [];

function makeTempSettings(initial: Record<string, unknown>): string {
   const dir = mkdtempSync(join(tmpdir(), 'agy-omp-settings-'));
   tempDirs.push(dir);
   const file = join(dir, 'settings.json');
   writeFileSync(file, JSON.stringify(initial, null, 2), 'utf8');
   return file;
}

afterEach(() => {
   while (tempDirs.length > 0) {
      const d = tempDirs.pop()!;
      rmSync(d, { recursive: true, force: true });
   }
});

describe('agy-settings & Orchestrator config sync', () => {
   test('reads and atomically updates orchestrator planner/executor while preserving unrelated keys', () => {
      const file = makeTempSettings({
         altScreenMode: 'never',
         model: 'Orchestrator (Neon)',
         orchestrator: {
            planner: 'Gemini 4 Neon (High)',
            executor: 'Gemini 4 Hydrogen (High)',
         },
         trustedWorkspaces: ['/workspace/project'],
      });

      expect(readOrchestratorConfig(file)).toEqual({
         planner: 'Gemini 4 Neon (High)',
         executor: 'Gemini 4 Hydrogen (High)',
      });

      const res = updateAgyCliSettings(
         {
            model: 'Orchestrator (Carbon)',
            orchestrator: {
               planner: 'Gemini 4 Carbon (High)',
               executor: 'Gemini 4 Neon (High)',
            },
         },
         file
      );
      expect(res.ok).toBe(true);

      const saved = JSON.parse(readFileSync(file, 'utf8'));
      expect(saved.altScreenMode).toBe('never');
      expect(saved.trustedWorkspaces).toEqual(['/workspace/project']);
      expect(saved.model).toBe('Orchestrator (Carbon)');
      expect(saved.orchestrator).toEqual({
         planner: 'Gemini 4 Carbon (High)',
         executor: 'Gemini 4 Neon (High)',
      });
      expect(existsSync(`${file}.lock`)).toBe(false);
   });

   test('partial orchestrator updates preserve object-form executor and unknown fields', () => {
      const file = makeTempSettings({
         orchestrator: {
            planner: 'Gemini 4 Neon (High)',
            executor: { model: 'Gemini 4 Hydrogen', effort: 'low', custom: true },
            routing: 'balanced',
         },
      });

      const res = updateAgyCliSettings(
         { orchestrator: { planner: 'Gemini 4 Carbon (High)' } },
         file
      );
      expect(res.ok).toBe(true);
      const saved = JSON.parse(readFileSync(file, 'utf8'));
      expect(saved.orchestrator).toEqual({
         planner: 'Gemini 4 Carbon (High)',
         executor: { model: 'Gemini 4 Hydrogen', effort: 'low', custom: true },
         routing: 'balanced',
      });
   });

   test('does not restore effort for unresolved models or unadvertised effort values', () => {
      const configOptions: AcpConfigOption[] = [
         {
            id: 'model',
            name: 'Model',
            category: 'model',
            type: 'select',
            currentValue: 'gemini-4-neon',
            options: [{ value: 'gemini-4-neon', name: 'Gemini 4 Neon' }],
         },
         {
            id: 'thought_level',
            name: 'Thinking Level',
            category: 'thought_level',
            type: 'select',
            currentValue: 'low',
            options: [{ value: 'low', name: 'Low' }],
         },
      ];
      const legacyModels: AcpLegacyModel[] = [
         { modelId: 'removed-model-high', name: 'Removed Model (High)' },
         { modelId: 'gemini-4-neon-xhigh', name: 'Gemini 4 Neon (XHigh)' },
      ];

      expect(resolveAcpModelTarget('Removed Model (High)', configOptions, legacyModels)).toEqual({
         legacyModelId: 'removed-model-high',
      });
      expect(
         computeModelRestorePlan('Removed Model (High)', configOptions, legacyModels)
      ).toBeNull();

      expect(resolveAcpModelTarget('Gemini 4 Neon (XHigh)', configOptions, legacyModels)).toEqual({
         modelValue: 'gemini-4-neon',
         legacyModelId: 'gemini-4-neon-xhigh',
      });
      expect(
         computeModelRestorePlan('Gemini 4 Neon (XHigh)', configOptions, legacyModels)
      ).toBeNull();
   });

   test('resolves display names and legacy IDs into ACP configOptions model + thought_level', () => {
      const configOptions: AcpConfigOption[] = [
         {
            id: 'model',
            name: 'Model',
            category: 'model',
            type: 'select',
            currentValue: 'gemini-4-neon',
            options: [
               { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
               { value: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
               { value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
               { value: 'gemini-pro-orchestrator', name: 'Orchestrator (Carbon)' },
            ],
         },
         {
            id: 'thought_level',
            name: 'Thinking Level',
            category: 'thought_level',
            type: 'select',
            currentValue: 'high',
            options: [
               { value: 'low', name: 'Low' },
               { value: 'medium', name: 'Medium' },
               { value: 'high', name: 'High' },
               { value: 'xhigh', name: 'Extra' },
            ],
         },
      ];
      const legacyModels: AcpLegacyModel[] = [
         { modelId: 'gemini-4-neon-high', name: 'Gemini 4 Neon (High)' },
         { modelId: 'gemini-4-neon-xhigh', name: 'Gemini 4 Neon (XHigh)' },
         { modelId: 'gemini-4-carbon-medium', name: 'Gemini 4 Carbon (Medium)' },
         { modelId: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
         { modelId: 'gemini-pro-orchestrator', name: 'Orchestrator (Carbon)' },
      ];

      expect(resolveAcpModelTarget('Orchestrator (Neon)', configOptions, legacyModels)).toEqual({
         modelValue: 'gemini-pro-orchestrator-neon',
      });

      expect(
         resolveAcpModelTarget('Gemini 4 Carbon (Medium)', configOptions, legacyModels)
      ).toEqual({
         modelValue: 'gemini-4-carbon',
         thoughtLevel: 'medium',
         legacyModelId: 'gemini-4-carbon-medium',
      });

      expect(resolveAcpModelTarget('gemini-4-neon-xhigh', configOptions, legacyModels)).toEqual({
         modelValue: 'gemini-4-neon',
         thoughtLevel: 'xhigh',
         legacyModelId: 'gemini-4-neon-xhigh',
      });
   });

   test('filters orchestrators out of worker candidates and formats compact labels', () => {
      const legacyModels: AcpLegacyModel[] = [
         { modelId: 'gemini-4-neon-high', name: 'Gemini 4 Neon (High)' },
         { modelId: 'gemini-4-hydrogen-high', name: 'Gemini 4 Hydrogen (High)' },
         { modelId: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
         { modelId: 'claude-opus-5-5-high', name: 'Claude Opus 5.5 (High)' },
      ];

      const candidates = getOrchestratorWorkerCandidates(legacyModels);
      expect(candidates.map(c => c.name)).toEqual([
         'Gemini 4 Neon (High)',
         'Gemini 4 Hydrogen (High)',
         'Claude Opus 5.5 (High)',
      ]);

      expect(isOrchestratorModelId('gemini-pro-orchestrator-neon')).toBe(true);
      expect(isOrchestratorModelId('Gemini 4 Neon')).toBe(false);
      expect(formatShortModelName('Gemini 4 Neon (XHigh)')).toBe('Neon XH');
      expect(formatShortModelName('Claude Opus 5.5 (High)')).toBe('Opus 5.5 H');
      expect(
         formatOrchestratorSummary({
            planner: 'Gemini 4 Carbon (High)',
            executor: 'Gemini 4 Hydrogen (Medium)',
         })
      ).toBe('Carbon H → Hydrogen M');
      expect(formatAgySettingsModelName('Gemini 4 Neon', 'Extra')).toBe('Gemini 4 Neon (XHigh)');
      expect(formatAgySettingsModelName('Orchestrator (Neon)', null)).toBe('Orchestrator (Neon)');
   });

   test('computeModelRestorePlan restores Orchestrator or model+effort after load/resume', () => {
      const makeLoadedConfig = (currentModel: string, currentEffort: string): AcpConfigOption[] => [
         {
            id: 'model',
            name: 'Model',
            category: 'model',
            type: 'select',
            currentValue: currentModel,
            options: [
               { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
               { value: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
               { value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
            ],
         },
         {
            id: 'thought_level',
            name: 'Thinking Level',
            category: 'thought_level',
            type: 'select',
            currentValue: currentEffort,
            options: [
               { value: 'low', name: 'Low' },
               { value: 'medium', name: 'Medium' },
               { value: 'high', name: 'High' },
            ],
         },
      ];
      const legacyModels: AcpLegacyModel[] = [
         { modelId: 'gemini-4-neon-high', name: 'Gemini 4 Neon (High)' },
         { modelId: 'gemini-4-carbon-medium', name: 'Gemini 4 Carbon (Medium)' },
         { modelId: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
      ];

      // Loaded session fell back to Gemini 4 Neon -> restore Orchestrator (Neon)
      expect(
         computeModelRestorePlan(
            'Orchestrator (Neon)',
            makeLoadedConfig('gemini-4-neon', 'high'),
            legacyModels
         )
      ).toEqual({
         modelConfigId: 'model',
         modelValue: 'gemini-pro-orchestrator-neon',
      });

      // Loaded session already matches Orchestrator (Neon) -> no-op
      expect(
         computeModelRestorePlan(
            'Orchestrator (Neon)',
            makeLoadedConfig('gemini-pro-orchestrator-neon', 'high'),
            legacyModels
         )
      ).toBeNull();

      // Restores both model and thought level
      expect(
         computeModelRestorePlan(
            'Gemini 4 Carbon (Medium)',
            makeLoadedConfig('gemini-4-neon', 'high'),
            legacyModels
         )
      ).toEqual({
         modelConfigId: 'model',
         modelValue: 'gemini-4-carbon',
         effortConfigId: 'thought_level',
         thoughtLevel: 'medium',
      });

      // Restores thought level only when model already matches
      expect(
         computeModelRestorePlan(
            'Gemini 4 Neon (High)',
            makeLoadedConfig('gemini-4-neon', 'low'),
            legacyModels
         )
      ).toEqual({
         modelConfigId: 'model',
         effortConfigId: 'thought_level',
         thoughtLevel: 'high',
      });
   });
});
