import { describe, expect, test } from 'bun:test';
import {
   formatQuotaSummarySeg,
   formatResetCountdown,
   formatUsageMarkdown,
   parseAgyUsageJson,
   selectActiveQuotaGroup,
} from '../src/acp/agy-usage.ts';

const SAMPLE_AGY_JSON = JSON.stringify({
   conversation_id: '',
   status: 'SUCCESS',
   response:
      'Gemini Models\tWeekly Limit Remaining\t43%\t2026-12-22T14:57:24Z\nGemini Models\tFive Hour Limit Remaining\t93%\t2026-12-17T11:57:24Z\n',
   command: {
      name: 'usage',
      data: {
         description: 'Within each group, models share a weekly limit and a 5-hour limit.',
         groups: [
            {
               name: 'Gemini Models',
               description:
                  'Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Hydrogen, Orchestrator (Neon), Orchestrator (Carbon)',
               buckets: [
                  {
                     id: 'gemini-weekly',
                     name: 'Weekly Limit Remaining',
                     window: 'weekly',
                     remaining_fraction: 0.43277955,
                     reset_time: '2026-12-22T14:57:24Z',
                  },
                  {
                     id: 'gemini-5h',
                     name: 'Five Hour Limit Remaining',
                     window: '5h',
                     remaining_fraction: 0.92927533,
                     reset_time: '2026-12-17T11:57:24Z',
                  },
               ],
            },
            {
               name: 'Claude and GPT models',
               description: 'Models within this group: Claude Opus 5.5, Claude Sonnet 5.5',
               buckets: [
                  {
                     id: '3p-weekly',
                     name: 'Weekly Limit Remaining',
                     window: 'weekly',
                     remaining_fraction: 0.2,
                     reset_time: '2026-12-23T00:42:12Z',
                  },
                  {
                     id: '3p-5h',
                     name: 'Five Hour Limit Remaining',
                     window: '5h',
                     remaining_fraction: 0.08,
                  },
               ],
            },
         ],
      },
   },
});

describe('agy-usage quota helpers', () => {
   const nowMs = Date.parse('2026-12-17T08:05:00Z');

   test('parseAgyUsageJson parses structured JSON, noisy prefix logs, and TSV fallback', () => {
      const snap = parseAgyUsageJson(`I1217 log line\n${SAMPLE_AGY_JSON}`, nowMs);
      expect(snap).not.toBeNull();
      expect(snap!.groups).toHaveLength(2);
      expect(snap!.groups[0]!.name).toBe('Gemini Models');
      expect(snap!.groups[0]!.buckets[0]!.remainingPct).toBe(43);
      expect(snap!.groups[0]!.buckets[0]!.usedPct).toBe(57);
      expect(snap!.groups[0]!.buckets[1]!.remainingPct).toBe(93);

      const tsvSnap = parseAgyUsageJson(
         'Gemini Models\tWeekly Limit Remaining\t43%\t2026-12-22T14:57:24Z\nGemini Models\tFive Hour Limit Remaining\t93%\t2026-12-17T11:57:24Z',
         nowMs
      );
      expect(tsvSnap?.groups[0]?.buckets).toHaveLength(2);
      expect(tsvSnap?.groups[0]?.buckets[0]?.window).toBe('weekly');
      expect(tsvSnap?.groups[0]?.buckets[1]?.window).toBe('5h');

      expect(parseAgyUsageJson('not json or tsv')).toBeNull();

      const missingAndWrongType = JSON.stringify({
         response: 'Gemini Models\tWeekly Limit Remaining\t43%\t2026-12-22T14:57:24Z\n',
         command: {
            data: {
               groups: [
                  {
                     name: 'Gemini Models',
                     buckets: [
                        { id: 'missing', name: 'Weekly', window: 'weekly' },
                        {
                           id: 'wrong',
                           name: 'Five Hour',
                           window: '5h',
                           remaining_fraction: '93%',
                        },
                     ],
                  },
               ],
            },
         },
      });
      const fallback = parseAgyUsageJson(missingAndWrongType, nowMs);
      expect(fallback).not.toBeNull();
      expect(fallback!.groups[0]!.buckets).toHaveLength(1);
      expect(fallback!.groups[0]!.buckets[0]!.remainingPct).toBe(43);

      const noUsable = JSON.stringify({
         command: {
            data: {
               groups: [
                  {
                     name: 'Gemini Models',
                     buckets: [{ id: 'missing', name: 'Weekly', window: 'weekly' }],
                  },
               ],
            },
         },
      });
      expect(parseAgyUsageJson(noUsable, nowMs)).toBeNull();
   });

   test('selectActiveQuotaGroup matches Gemini/Orchestrator vs Claude/GPT models', () => {
      const snap = parseAgyUsageJson(SAMPLE_AGY_JSON, nowMs)!;
      expect(selectActiveQuotaGroup(snap, 'Orchestrator (Neon)')?.name).toBe('Gemini Models');
      expect(selectActiveQuotaGroup(snap, 'Gemini 4 Neon (High)')?.name).toBe('Gemini Models');
      expect(selectActiveQuotaGroup(snap, 'Claude Sonnet 5.5')?.name).toBe('Claude and GPT models');
      expect(selectActiveQuotaGroup(snap, 'claude-opus-5-5')?.name).toBe('Claude and GPT models');
      expect(selectActiveQuotaGroup(snap, '')?.name).toBe('Gemini Models');
   });

   test('formatResetCountdown formats days, hours, minutes, sub-minute, and empty/past', () => {
      expect(formatResetCountdown(null, nowMs)).toBe('');
      expect(formatResetCountdown('2026-12-17T08:00:00Z', nowMs)).toBe('');
      expect(formatResetCountdown('2026-12-17T08:05:30Z', nowMs)).toBe('<1m');
      expect(formatResetCountdown('2026-12-17T08:47:00Z', nowMs)).toBe('42m');
      expect(formatResetCountdown('2026-12-17T11:57:24Z', nowMs)).toBe('3h 52m');
      expect(formatResetCountdown('2026-12-22T14:57:24Z', nowMs)).toBe('5d 6h');
   });

   test('formatQuotaSummarySeg computes compact label, warning/error tones, and multi-group tooltip', () => {
      const snap = parseAgyUsageJson(SAMPLE_AGY_JSON, nowMs)!;

      const gem = formatQuotaSummarySeg(snap, 'Orchestrator (Neon)', nowMs)!;
      expect(gem.text).toBe('5h 93% · wk 43%');
      expect(gem.tone).toBeUndefined();
      expect(gem.tooltip).toContain('Gemini Models (active)');
      expect(gem.tooltip).toContain('resets in 3h 52m');

      const claude = formatQuotaSummarySeg(snap, 'Claude Sonnet 5.5', nowMs)!;
      expect(claude.text).toBe('5h 8% · wk 20%');
      expect(claude.tone).toBe('error');

      // Warning tone when min remaining is <= 25% and > 10%
      const warnSnap = parseAgyUsageJson(
         JSON.stringify({
            command: {
               data: {
                  groups: [
                     {
                        name: 'Gemini Models',
                        buckets: [
                           {
                              id: 'g-5h',
                              name: 'Five Hour',
                              window: '5h',
                              remaining_fraction: 0.22,
                           },
                        ],
                     },
                  ],
               },
            },
         }),
         nowMs
      )!;
      expect(formatQuotaSummarySeg(warnSnap, 'Gemini', nowMs)?.tone).toBe('warning');
   });

   test('formatUsageMarkdown renders markdown table and handles errors cleanly', () => {
      const snap = parseAgyUsageJson(SAMPLE_AGY_JSON, nowMs)!;
      const md = formatUsageMarkdown(snap, 'Orchestrator (Neon)', nowMs);
      expect(md).toContain(
         '**Antigravity Quota** (Gemini Models): **weekly 43%** · **5h 93%** remaining'
      );
      expect(md).toContain('| **Gemini Models** (active) | 5-Hour | **93%** | 3h 52m |');
      // Missing reset time on a non-full bucket is unknown, not "Full".
      expect(md).toContain('| Claude and GPT models | 5-Hour | **8%** | Unknown |');

      const errMd = formatUsageMarkdown({ fetchedAt: nowMs, groups: [], error: 'not logged in' });
      expect(errMd).toContain('Could not fetch Antigravity quota usage: not logged in.');
   });
});
