import { afterAll, describe, expect, test } from 'bun:test';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { checkAgyAuthStatus, runAgyLogin } from '../src/acp/agy-auth.ts';
import { AcpClient, type PermissionOutcome } from '../src/acp/client.ts';
import type { AcpRequestPermissionParams, AcpSessionUpdate } from '../src/acp/types.ts';

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
   const dir = mkdtempSync(join(tmpdir(), prefix));
   tempDirs.push(dir);
   return dir;
}

afterAll(() => {
   for (const dir of tempDirs) {
      rmSync(dir, { recursive: true, force: true });
   }
});

const FAKE_WORKER_SOURCE = `
const received = [];
const agentResponses = [];
const pendingAgent = new Map();
let nextRequestId = 700;
let permId = 600;
let inFlightId = 500;

function send(obj) {
   process.stdout.write(JSON.stringify(obj) + '\\n');
}

function notice(title, description, sessionId) {
   send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
         sessionId: sessionId || 'sess-1',
         update: { sessionUpdate: 'notice', severity: 'info', title, description },
      },
   });
}

function handle(msg) {
   received.push(msg);
   if (msg.id !== undefined && !msg.method) {
      agentResponses.push({ id: msg.id, result: msg.result, error: msg.error });
      const meta = pendingAgent.get(msg.id);
      if (meta) {
         pendingAgent.delete(msg.id);
         if (meta.type === 'fs') {
            notice('fs-result', JSON.stringify({ id: msg.id, result: msg.result, error: msg.error }));
         }
         if (meta.type === 'perm') {
            const outcome = msg.result && msg.result.outcome && msg.result.outcome.outcome;
            notice('perm-outcome', String(msg.id) + ':' + String(outcome));
         }
         if (meta.promptId !== undefined && meta.resolvePrompt !== false) {
            send({ jsonrpc: '2.0', id: meta.promptId, result: { stopReason: 'end_turn' } });
         }
      }
      return;
   }
   const method = msg.method;
   if (method === 'initialize') {
      send({
         jsonrpc: '2.0',
         id: msg.id,
         result: {
            protocolVersion: 1,
            agentCapabilities: {
               loadSession: true,
               sessionCapabilities: { resume: {}, close: {}, delete: {} },
               auth: { logout: {} },
            },
         },
      });
      return;
   }
   if (method === 'session/new') {
      send({ jsonrpc: '2.0', id: msg.id, result: { sessionId: 'sess-1' } });
      return;
   }
   if (method === 'session/load' || method === 'session/resume') {
      send({ jsonrpc: '2.0', id: msg.id, result: {} });
      return;
   }
   if (method === 'session/fork') {
      send({ jsonrpc: '2.0', id: msg.id, result: { sessionId: 'sess-fork' } });
      return;
   }
   if (method === 'session/list') {
      send({ jsonrpc: '2.0', id: msg.id, result: { sessions: [] } });
      return;
   }
   if (method === 'session/close' || method === 'session/delete') {
      send({ jsonrpc: '2.0', id: msg.id, result: {} });
      return;
   }
   if (method === 'session/prompt') {
      const text = msg.params && msg.params.prompt && msg.params.prompt[0] && msg.params.prompt[0].text;
      let payload = {};
      try { payload = JSON.parse(text); } catch {}
      if (payload.cmd === 'read' || payload.cmd === 'write') {
         const id = nextRequestId++;
         pendingAgent.set(id, { type: 'fs', promptId: msg.id });
         const params = {
            sessionId: payload.sessionId,
            path: payload.path,
            ...(payload.line !== undefined ? { line: payload.line } : {}),
            ...(payload.limit !== undefined ? { limit: payload.limit } : {}),
            ...(payload.cmd === 'write' ? { content: payload.content } : {}),
         };
         send({
            jsonrpc: '2.0',
            id,
            method: payload.cmd === 'read' ? 'fs/read_text_file' : 'fs/write_text_file',
            params,
         });
         return;
      }
      if (payload.cmd === 'inflight') {
         pendingAgent.set(inFlightId, { type: 'fs-inflight', promptId: msg.id, resolvePrompt: false });
         send({
            jsonrpc: '2.0',
            id: inFlightId,
            method: 'fs/read_text_file',
            params: { sessionId: payload.sessionId, path: payload.path },
         });
         notice('start-inflight', 'go');
         return;
      }
      if (payload.cmd === 'perm-both') {
         const id1 = permId++;
         const id2 = permId++;
         pendingAgent.set(id1, { type: 'perm' });
         pendingAgent.set(id2, { type: 'perm' });
         send({
            jsonrpc: '2.0',
            id: id1,
            method: 'session/request_permission',
            params: {
               sessionId: 'sess-1',
               toolCall: { toolCallId: 't1', title: 'One' },
               options: [{ optionId: 'allow-once', name: 'Allow once', kind: 'allow_once' }],
            },
         });
         send({
            jsonrpc: '2.0',
            id: id2,
            method: 'session/request_permission',
            params: {
               sessionId: 'sess-2',
               toolCall: { toolCallId: 't2', title: 'Two' },
               options: [{ optionId: 'allow-once', name: 'Allow once', kind: 'allow_once' }],
            },
         });
         notice('perm-sent', String(id1) + ',' + String(id2));
         return;
      }
      send({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } });
      return;
   }
   if (method === 'session/cancel') return;
   if (method === 'test/env') {
      send({ jsonrpc: '2.0', id: msg.id, result: { token: process.env.OSC7577_TOKEN ?? null } });
      return;
   }
   if (method === 'test/malformed') {
      process.stdout.write('null\\n');
      send({ jsonrpc: '2.0', id: msg.id, result: { ok: true } });
      return;
   }
   if (method === 'test/responses') {
      send({ jsonrpc: '2.0', id: msg.id, result: { responses: agentResponses } });
      return;
   }
   if (method === 'test/received') {
      send({ jsonrpc: '2.0', id: msg.id, result: { received } });
      return;
   }
   send({ jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: 'unknown method ' + String(method) } });
}

process.stdin.setEncoding('utf8');
let buffer = '';
process.stdin.on('data', chunk => {
   buffer += chunk;
   let nl = buffer.indexOf('\\n');
   while (nl !== -1) {
      const line = buffer.slice(0, nl).trim();
      buffer = buffer.slice(nl + 1);
      if (line) {
         try { handle(JSON.parse(line)); } catch {}
      }
      nl = buffer.indexOf('\\n');
   }
});
`;

function createFakeWorker(dir: string): string {
   const script = join(dir, 'fake-agy-worker.ts');
   writeFileSync(script, FAKE_WORKER_SOURCE, 'utf8');
   return script;
}

function createClient(
   root: string,
   script: string,
   onSessionUpdate?: (sessionId: string, update: AcpSessionUpdate) => void,
   onPermissionRequest?: Parameters<typeof makeClientOptions>[2]
): AcpClient {
   const opts = makeClientOptions(root, script, onPermissionRequest);
   if (onSessionUpdate) {
      opts.onSessionUpdate = onSessionUpdate;
   }
   return new AcpClient(opts);
}

function makeClientOptions(
   root: string,
   script: string,
   onPermissionRequest?: (
      params: AcpRequestPermissionParams
   ) => Promise<{ outcome: 'selected'; optionId: string } | { outcome: 'cancelled' }>
) {
   return {
      binary: process.execPath,
      args: [script],
      cwd: root,
      onSessionUpdate: (_sessionId: string, _update: AcpSessionUpdate) => {},
      onPermissionRequest: onPermissionRequest ?? (async () => ({ outcome: 'cancelled' as const })),
   };
}

class NoticeCollector {
   private items: Array<{ title: string; description?: string | null }> = [];
   private waiters: Array<{ title: string; resolve: (description: string) => void }> = [];

   push(title: string, description?: string | null): void {
      const idx = this.waiters.findIndex(w => w.title === title);
      if (idx !== -1) {
         const [waiter] = this.waiters.splice(idx, 1);
         waiter!.resolve(description ?? '');
         return;
      }
      this.items.push({ title, description });
   }

   waitFor(title: string): Promise<string> {
      const idx = this.items.findIndex(item => item.title === title);
      if (idx !== -1) {
         const [found] = this.items.splice(idx, 1);
         return Promise.resolve(found!.description ?? '');
      }
      return new Promise(resolve => {
         this.waiters.push({ title, resolve });
      });
   }
}

describe('AcpClient review fixes', () => {
   test('strips OSC7577_TOKEN, rejects duplicate starts, validates malformed frames, and rejects calls after stop', async () => {
      const dir = makeTempDir('agy-omp-client-');
      const script = createFakeWorker(dir);
      const prevToken = process.env.OSC7577_TOKEN;
      process.env.OSC7577_TOKEN = 'secret-pane-token';
      const client = createClient(dir, script);
      try {
         await client.start();
         expect(await client.request('test/env')).toEqual({ token: null });
         await expect(client.start()).rejects.toThrow('already running');
         expect(await client.request('test/malformed')).toEqual({ ok: true });
         const internals = client as unknown as {
            sendTransportJson: (transport: unknown, obj: unknown) => boolean;
         };
         const originalSend = internals.sendTransportJson;
         internals.sendTransportJson = () => false;
         await expect(client.listSessions()).rejects.toThrow('stdin is unavailable');
         internals.sendTransportJson = originalSend;
         client.stop();
         await expect(client.listSessions()).rejects.toThrow('not running');
      } finally {
         client.stop();
         if (prevToken === undefined) delete process.env.OSC7577_TOKEN;
         else process.env.OSC7577_TOKEN = prevToken;
      }
   });

   test('does not leak an in-flight reply from a stopped worker into a restarted worker', async () => {
      const dir = makeTempDir('agy-omp-client-restart-');
      const script = createFakeWorker(dir);
      const inside = join(dir, 'inside.txt');
      writeFileSync(inside, 'hello\n', 'utf8');
      let restartPromise: Promise<void> | null = null;
      const notices = new NoticeCollector();
      const client = createClient(dir, script, (_sid, update) => {
         if (update.sessionUpdate === 'notice') {
            notices.push(update.title, update.description);
            if (update.title === 'start-inflight' && !restartPromise) {
               restartPromise = (async () => {
                  client.stop();
                  await client.start();
               })();
            }
         }
      });
      try {
         await client.start();
         await client.newSession(dir);
         void client
            .prompt('sess-1', [
               {
                  type: 'text',
                  text: JSON.stringify({ cmd: 'inflight', sessionId: 'sess-1', path: inside }),
               },
            ])
            .catch(() => {});
         await notices.waitFor('start-inflight');
         await restartPromise;
         const { received } = (await client.request('test/received')) as {
            received: Array<{ id?: number; method?: string }>;
         };
         expect(received.some(m => m.id === 500 && !m.method)).toBe(false);
      } finally {
         client.stop();
      }
   });

   test('cancel settles its session permissions as cancelled and leaves other sessions queued', async () => {
      const dir = makeTempDir('agy-omp-client-perm-');
      const script = createFakeWorker(dir);
      const notices = new NoticeCollector();
      const calls: string[] = [];
      const firstPermission = Promise.withResolvers<PermissionOutcome>();
      const client = createClient(
         dir,
         script,
         (_sid, update) => {
            if (update.sessionUpdate === 'notice') {
               notices.push(update.title, update.description);
            }
         },
         async params => {
            calls.push(params.sessionId);
            if (params.sessionId === 'sess-1') {
               return firstPermission.promise;
            }
            return { outcome: 'selected', optionId: 'allow-once' };
         }
      );
      try {
         await client.start();
         void client
            .prompt('sess-1', [{ type: 'text', text: JSON.stringify({ cmd: 'perm-both' }) }])
            .catch(() => {});
         const sent = await notices.waitFor('perm-sent');
         const [id1, id2] = sent.split(',').map(Number);
         client.cancel('sess-1');
         const outcomes = [
            await notices.waitFor('perm-outcome'),
            await notices.waitFor('perm-outcome'),
         ];
         expect(outcomes).toEqual([`${id1}:cancelled`, `${id2}:selected`]);
         expect(calls).toEqual(['sess-1', 'sess-2']);

         firstPermission.resolve({ outcome: 'selected', optionId: 'allow-once' });
         await client.request('test/env');
         const second = (await client.request('test/responses')) as {
            responses: Array<{ id: number; result?: { outcome?: { outcome?: string } } }>;
         };
         const firstAfter = second.responses.filter(r => r.id === id1);
         expect(firstAfter).toHaveLength(1);
         expect(firstAfter[0]?.result?.outcome?.outcome).toBe('cancelled');
      } finally {
         client.stop();
      }
   });

   test('filesystem requests honor session roots, line limits, and cross-platform paths', async () => {
      const dir = makeTempDir('agy-omp-client-fs-');
      const outsideDir = makeTempDir('agy-omp-client-outside-');
      const script = createFakeWorker(dir);
      const inside = join(dir, 'lines.txt');
      writeFileSync(inside, 'alpha\nbeta\n', 'utf8');
      const notices = new NoticeCollector();
      const client = createClient(dir, script, (_sid, update) => {
         if (update.sessionUpdate === 'notice') {
            notices.push(update.title, update.description);
         }
      });
      try {
         await client.start();
         await client.newSession(dir);

         const readCmd = (payload: Record<string, unknown>) =>
            client.prompt('sess-1', [{ type: 'text', text: JSON.stringify(payload) }]);
         const nextFsResult = async () => {
            const description = await notices.waitFor('fs-result');
            return JSON.parse(description || '{}') as {
               result?: { content?: string };
               error?: { message: string };
            };
         };

         const linePromise = readCmd({
            cmd: 'read',
            sessionId: 'sess-1',
            path: inside,
            line: 2,
            limit: 1,
         });
         expect((await nextFsResult()).result?.content).toBe('beta\n');
         await linePromise;

         const zeroPromise = readCmd({ cmd: 'read', sessionId: 'sess-1', path: inside, limit: 0 });
         expect((await nextFsResult()).result?.content).toBe('');
         await zeroPromise;

         const writePath = join(dir, 'nested', 'out.txt');
         const writePromise = readCmd({
            cmd: 'write',
            sessionId: 'sess-1',
            path: writePath,
            content: 'written',
         });
         const writeResult = await nextFsResult();
         expect(writeResult.error).toBeUndefined();
         await writePromise;
         expect(readFileSync(writePath, 'utf8')).toBe('written');

         const outside = join(outsideDir, 'secret.txt');
         writeFileSync(outside, 'secret', 'utf8');
         const outPromise = readCmd({ cmd: 'read', sessionId: 'sess-1', path: outside });
         expect((await nextFsResult()).error?.message).toContain('outside the workspace roots');
         await outPromise;

         const relPromise = readCmd({ cmd: 'read', sessionId: 'sess-1', path: 'relative.txt' });
         expect((await nextFsResult()).error?.message).toContain('absolute');
         await relPromise;

         const unknownPromise = readCmd({ cmd: 'read', sessionId: 'sess-unknown', path: inside });
         expect((await nextFsResult()).error?.message).toContain('No workspace roots');
         await unknownPromise;

         const writeOutsidePath = join(outsideDir, 'created.txt');
         const writeOutPromise = readCmd({
            cmd: 'write',
            sessionId: 'sess-1',
            path: writeOutsidePath,
            content: 'nope',
         });
         expect((await nextFsResult()).error?.message).toContain('outside the workspace roots');
         await writeOutPromise;
         expect(existsSync(writeOutsidePath)).toBe(false);
      } finally {
         client.stop();
      }
   });
});

describe('agy-auth review fixes', () => {
   test('strips the resume token from auth subprocesses and keeps stdout/stderr URL framing separate', async () => {
      const dir = makeTempDir('agy-omp-auth-');
      const mock = join(dir, 'mock-agy.ts');
      writeFileSync(
         mock,
         [
            'const args = process.argv.slice(2);',
            'if (args[0] === "login" && args.includes("--status")) {',
            '  console.log("TOKEN=" + (process.env.OSC7577_TOKEN ?? "none"));',
            '  process.exit(0);',
            '}',
            'if (args[0] === "login") {',
            '  process.stdout.write("Open https://accounts.example.test/auth?");',
            '  await new Promise(r => setTimeout(r, 30));',
            '  process.stderr.write("interleaved stderr log\\n");',
            '  await new Promise(r => setTimeout(r, 30));',
            '  process.stdout.write("state=xyz.\\n");',
            '  process.exit(0);',
            '}',
            'process.exit(2);',
         ].join('\n'),
         'utf8'
      );
      const prevToken = process.env.OSC7577_TOKEN;
      process.env.OSC7577_TOKEN = 'auth-secret-token';
      try {
         const status = await checkAgyAuthStatus({ binary: mock });
         expect(status.signedIn).toBe(true);
         expect(status.detail).toContain('TOKEN=none');
         expect(status.detail).not.toContain('auth-secret-token');

         const seen: string[] = [];
         const login = await runAgyLogin({ binary: mock, onUrl: url => seen.push(url) });
         expect(login.ok).toBe(true);
         expect(seen).toEqual(['https://accounts.example.test/auth?state=xyz']);
      } finally {
         if (prevToken === undefined) delete process.env.OSC7577_TOKEN;
         else process.env.OSC7577_TOKEN = prevToken;
      }
   });
});
