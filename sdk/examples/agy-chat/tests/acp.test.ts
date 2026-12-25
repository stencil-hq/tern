import { afterEach, describe, expect, test } from 'bun:test';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
   AcpClient,
   DEFAULT_AGY_ARGS,
   permissionLabels,
   permissionOutcome,
   type AcpPermissionOption,
   type AcpPermissionOutcome,
   type AcpRequestPermissionParams,
   type AcpSessionUpdate,
} from '../src/acp.ts';

const fakeAgent = fileURLToPath(new URL('./fake-agy.ts', import.meta.url));

const STANDARD: readonly AcpPermissionOption[] = [
   { optionId: 'once', name: 'Allow once', kind: 'allow_once' },
   { optionId: 'always', name: 'Always allow', kind: 'allow_always' },
   { optionId: 'reject', name: 'Reject', kind: 'reject_once' },
];

describe('permission choices', () => {
   test('map allow, always and deny to the matching agent options', () => {
      expect(permissionOutcome(STANDARD, 'allow')).toEqual({
         outcome: 'selected',
         optionId: 'once',
      });
      expect(permissionOutcome(STANDARD, 'always')).toEqual({
         outcome: 'selected',
         optionId: 'always',
      });
      expect(permissionOutcome(STANDARD, 'deny')).toEqual({
         outcome: 'selected',
         optionId: 'reject',
      });
   });

   test('fall back to the options the agent offers, or cancel', () => {
      const onceAndReject: readonly AcpPermissionOption[] = [
         { optionId: 'once', name: 'Allow once', kind: 'allow_once' },
         { optionId: 'reject', name: 'Reject', kind: 'reject_once' },
      ];
      expect(permissionOutcome(onceAndReject, 'always')).toEqual({
         outcome: 'selected',
         optionId: 'once',
      });
      expect(permissionLabels(onceAndReject).always).toBe(false);
      expect(permissionOutcome([STANDARD[2]!], 'allow')).toEqual({ outcome: 'cancelled' });
      expect(permissionOutcome([STANDARD[0]!], 'deny')).toEqual({ outcome: 'cancelled' });
      expect(permissionLabels(STANDARD)).toEqual({
         allow: 'Allow once',
         always: 'Always allow',
         deny: 'Reject',
      });
   });
});

describe('AcpClient', () => {
   const clients: AcpClient[] = [];

   afterEach(() => {
      for (const client of clients) client.stop();
      clients.length = 0;
   });

   function startClient(
      onPermission: (
         params: AcpRequestPermissionParams
      ) => Promise<AcpPermissionOutcome> = async () => ({
         outcome: 'cancelled',
      })
   ): { readonly client: AcpClient; readonly updates: AcpSessionUpdate[] } {
      const updates: AcpSessionUpdate[] = [];
      const client = new AcpClient({
         binary: process.execPath,
         args: ['run', fakeAgent, ...DEFAULT_AGY_ARGS],
         cwd: process.cwd(),
         onUpdate: (_sessionId, update) => {
            updates.push(update);
         },
         onPermission,
      });
      clients.push(client);
      return { client, updates };
   }

   test('initializes, authenticates, opens a session and streams a reply', async () => {
      const { client, updates } = startClient();
      await client.start();
      const { sessionId } = await client.newSession(process.cwd());
      expect(sessionId).toBe('session-test');
      const result = await client.prompt(sessionId, 'hello');
      expect(result.stopReason).toBe('end_turn');
      const reply = updates.find(update => update.sessionUpdate === 'agent_message_chunk');
      expect(reply?.content?.text).toBe('echo: hello');
   });

   test('settles concurrent permission requests in any order', async () => {
      const waiting = new Map<string, (outcome: AcpPermissionOutcome) => void>();
      const { promise: bothArrived, resolve: arrived } = Promise.withResolvers<void>();
      const { client, updates } = startClient(
         params =>
            new Promise<AcpPermissionOutcome>(resolve => {
               waiting.set(params.toolCall.toolCallId, resolve);
               if (waiting.size === 2) arrived();
            })
      );
      await client.start();
      const { sessionId } = await client.newSession(process.cwd());
      const turn = client.prompt(sessionId, 'two');
      await bothArrived;
      expect([...waiting.keys()].sort()).toEqual(['tool-a', 'tool-b']);
      waiting.get('tool-b')?.({ outcome: 'selected', optionId: 'always' });
      waiting.get('tool-a')?.({ outcome: 'selected', optionId: 'once' });
      const result = await turn;
      expect(result.stopReason).toBe('end_turn');
      const answer = updates
         .filter(update => update.sessionUpdate === 'agent_message_chunk')
         .map(update => update.content?.text ?? '')
         .join('');
      expect(answer).toBe('tool-a=once tool-b=always');
   });

   test('answers a permission request when its promise resolves', async () => {
      const { client, updates } = startClient(async params => {
         const option = params.options.find(o => o.kind === 'allow_once');
         return option
            ? { outcome: 'selected', optionId: option.optionId }
            : { outcome: 'cancelled' };
      });
      await client.start();
      const { sessionId } = await client.newSession(process.cwd());
      await client.prompt(sessionId, 'approve');
      const answer = updates
         .filter(update => update.sessionUpdate === 'agent_message_chunk')
         .map(update => update.content?.text ?? '')
         .join('');
      expect(answer).toContain('Applied');
      expect(answer).toContain('once');
   });

   test('reads a file for the agent when it asks', async () => {
      const dir = await mkdtemp(join(tmpdir(), 'agy-chat-'));
      try {
         const file = join(dir, 'note.txt');
         await writeFile(file, 'hello file\n', 'utf8');
         const { client, updates } = startClient();
         await client.start();
         const { sessionId } = await client.newSession(process.cwd());
         await client.prompt(sessionId, `read:${file}`);
         const answer = updates
            .filter(update => update.sessionUpdate === 'agent_message_chunk')
            .map(update => update.content?.text ?? '')
            .join('');
         expect(answer).toBe('read: hello file');
      } finally {
         await rm(dir, { recursive: true, force: true });
      }
   });
});
