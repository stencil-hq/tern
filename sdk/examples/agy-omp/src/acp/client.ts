import { mkdir, readFile, realpath, writeFile } from 'node:fs/promises';
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { subprocessEnv } from './resume-protocol.ts';
import type {
   AcpContentBlock,
   AcpInitializeResult,
   AcpListSessionsResult,
   AcpNewSessionResult,
   AcpPromptResult,
   AcpRequestPermissionParams,
   AcpSessionUpdate,
   JsonRpcId,
   JsonRpcNotification,
   JsonRpcRequest,
} from './types.ts';

/** Configuration for a single `agy acp` worker managed by {@link AcpClient}. */
export interface AcpClientOptions {
   /** Executable to launch; defaults to `agy`. */
   binary?: string;
   /** Arguments passed to the worker; defaults to `acp --process-per-session`. */
   args?: string[];
   /** Working directory for the worker process. */
   cwd: string;
   /** Pass `--sandbox` to the worker. */
   sandbox?: boolean;
   /** Pass `--dangerously-skip-permissions` to the worker. */
   skipPermissions?: boolean;
   /** Optional `--agent` name. */
   agent?: string;
   /** Extra `--add-dir` workspace roots. */
   addDirs?: string[];
   /** Called for every `session/update` notification from the worker. */
   onSessionUpdate: (sessionId: string, update: AcpSessionUpdate) => void;
   /** Called for permission requests; resolve with a selection or cancelled. */
   onPermissionRequest: (params: AcpRequestPermissionParams) => Promise<PermissionOutcome>;
   /** Called for each stderr line from the worker. */
   onStderr?: (line: string) => void;
   /** Called when the worker exits unexpectedly (not after {@link AcpClient.stop}). */
   onExit?: (code: number | null) => void;
}

/** Outcome returned to the agent for a `session/request_permission` request. */
export type PermissionOutcome =
   | { outcome: 'selected'; optionId: string }
   | { outcome: 'cancelled' };

interface PendingRpc {
   resolve: (value: unknown) => void;
   reject: (err: Error) => void;
}

interface QueuedPermissionRequest {
   id: JsonRpcId;
   params: AcpRequestPermissionParams;
}

interface WorkerTransport {
   proc: ReturnType<typeof Bun.spawn>;
   alive: boolean;
   stopped: boolean;
   pending: Map<JsonRpcId, PendingRpc>;
   permissionQueue: QueuedPermissionRequest[];
   activePermission: QueuedPermissionRequest | null;
   /** Absolute workspace root set for each active session id. */
   sessionRoots: Map<string, Set<string>>;
}

class AcpHostError extends Error {
   readonly code: number;

   constructor(code: number, message: string) {
      super(message);
      this.code = code;
   }
}

function isRecord(value: unknown): value is Record<string, unknown> {
   return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

function isJsonRpcId(value: unknown): value is JsonRpcId {
   return typeof value === 'string' || typeof value === 'number';
}

/**
 * Builds the worker arguments from the base ACP args and client options.
 */
export function buildAcpWorkerArgs(
   baseArgs: string[],
   opts: Pick<AcpClientOptions, 'sandbox' | 'skipPermissions' | 'agent' | 'addDirs'>
): string[] {
   const fullArgs = [...baseArgs];
   if (opts.sandbox) fullArgs.push('--sandbox');
   if (opts.skipPermissions) fullArgs.push('--dangerously-skip-permissions');
   if (opts.agent) fullArgs.push('--agent', opts.agent);
   if (opts.addDirs) {
      for (const d of opts.addDirs) fullArgs.push('--add-dir', d);
   }
   return fullArgs;
}

function splitInclusiveLines(text: string): string[] {
   const lines: string[] = [];
   let start = 0;
   while (start < text.length) {
      const nl = text.indexOf('\n', start);
      if (nl === -1) {
         lines.push(text.slice(start));
         break;
      }
      lines.push(text.slice(start, nl + 1));
      start = nl + 1;
   }
   return lines;
}

function normalizedForCompare(value: string, platform: NodeJS.Platform): string {
   return platform === 'win32' ? value.toLowerCase() : value;
}

function isPathInsideRoot(
   target: string,
   root: string,
   platform: NodeJS.Platform = process.platform
): boolean {
   const targetNorm = normalizedForCompare(target, platform);
   const rootNorm = normalizedForCompare(root, platform);
   const rel = relative(rootNorm, targetNorm);
   if (rel === '') return true;
   if (rel === '..' || rel.startsWith(`..${sep}`) || isAbsolute(rel)) return false;
   return true;
}

/**
 * Resolves `rawPath` to its canonical form, walking up to the nearest existing
 * ancestor when the target file does not exist yet.
 */
async function canonicalizeForScope(rawPath: string): Promise<string | null> {
   let current = resolve(rawPath);
   const suffix: string[] = [];
   while (true) {
      try {
         const real = await realpath(current);
         return suffix.length > 0 ? join(real, ...suffix.reverse()) : real;
      } catch (err) {
         const code = err instanceof Error && 'code' in err ? (err as { code?: string }).code : '';
         if (code !== 'ENOENT') return null;
         const parent = dirname(current);
         if (parent === current) return null;
         suffix.push(basename(current));
         current = parent;
      }
   }
}

/**
 * Client for a single `agy acp` worker process.
 *
 * The client owns exactly one live worker at a time: calling {@link start}
 * while a worker is running throws until {@link stop} is called. Every
 * outgoing RPC settles: responses resolve it, a worker exit or {@link stop}
 * rejects it, and a write to a closed stdin rejects immediately. Permission
 * RPCs are cancelled for their session when {@link cancel} is called or when
 * the worker stops. File-system RPCs are confined to each session's registered
 * workspace roots and are rejected for unknown sessions or paths outside them.
 */
export class AcpClient {
   private transport: WorkerTransport | null = null;
   private nextId = 0;
   private opts: AcpClientOptions;
   private initResult: AcpInitializeResult | null = null;
   private closed = false;

   /** Creates a client bound to one worker configuration. */
   constructor(opts: AcpClientOptions) {
      this.opts = opts;
   }

   /** Returns the result of the most recent successful `initialize` call. */
   getInitializeResult(): AcpInitializeResult | null {
      return this.initResult;
   }

   /** Whether a worker process is currently running. */
   isRunning(): boolean {
      return Boolean(this.transport?.alive);
   }

   /** Toggles `--dangerously-skip-permissions` for the next worker launch. */
   setSkipPermissions(enabled: boolean): void {
      this.opts = { ...this.opts, skipPermissions: enabled };
   }

   /** Returns the configured skip-permissions flag. */
   getSkipPermissions(): boolean {
      return Boolean(this.opts.skipPermissions);
   }

   /**
    * Launches the worker and performs the ACP `initialize` handshake.
    * Throws if a worker is already running; call {@link stop} first.
    */
   async start(): Promise<AcpInitializeResult> {
      if (this.transport?.alive) {
         throw new Error('ACP worker is already running; call stop() before starting another one');
      }
      this.closed = false;
      this.initResult = null;
      const bin = this.opts.binary ?? 'agy';
      const args = this.opts.args ?? ['acp', '--process-per-session'];
      const fullArgs = buildAcpWorkerArgs(args, this.opts);

      const proc = Bun.spawn([bin, ...fullArgs], {
         cwd: this.opts.cwd,
         stdin: 'pipe',
         stdout: 'pipe',
         stderr: 'pipe',
         env: subprocessEnv(),
      });
      const transport: WorkerTransport = {
         proc,
         alive: true,
         stopped: false,
         pending: new Map(),
         permissionQueue: [],
         activePermission: null,
         sessionRoots: new Map(),
      };
      this.transport = transport;

      void this.readLineStream(proc.stdout as ReadableStream<Uint8Array>, line => {
         if (this.transport === transport && transport.alive) {
            this.handleStdoutLine(transport, line);
         }
      });
      void this.readLineStream(proc.stderr as ReadableStream<Uint8Array>, line => {
         if (this.transport === transport && transport.alive) {
            this.opts.onStderr?.(line);
         }
      });

      void proc.exited.then(code => {
         if (transport.alive) {
            transport.alive = false;
            this.settlePermissionRequests(transport);
            for (const [, pending] of transport.pending) {
               pending.reject(new Error(`agy acp exited with code ${code}`));
            }
            transport.pending.clear();
         }
         if (this.transport === transport) {
            this.transport = null;
         }
         if (!transport.stopped) {
            this.opts.onExit?.(code);
         }
      });

      try {
         const result = await this.request<AcpInitializeResult>('initialize', {
            protocolVersion: 1,
            clientCapabilities: {
               fs: { readTextFile: true, writeTextFile: true },
               session: {
                  notices: {},
                  compaction: {},
                  configOptions: { boolean: {} },
               },
            },
            clientInfo: {
               name: 'agy-omp',
               title: 'Antigravity OMP',
               version: '0.1.0',
            },
         });
         if (this.transport !== transport || !transport.alive) {
            throw new Error('ACP worker exited during initialization');
         }
         this.initResult = result;
         return result;
      } catch (err) {
         if (this.transport === transport) {
            this.stop();
         }
         throw err;
      }
   }

   /**
    * Calls ACP `authenticate` with `methodId` (or the first advertised method).
    * Returns null when no auth method is available or the call fails.
    */
   async authenticate(
      methodId?: string
   ): Promise<{ _meta?: { antigravity?: { tier?: { name?: string; id?: string } } } } | null> {
      const id = methodId ?? this.initResult?.authMethods?.[0]?.id;
      if (!id) return null;
      try {
         return await this.request('authenticate', { methodId: id });
      } catch {
         return null;
      }
   }

   /** Returns auth methods advertised during `initialize`. */
   getAuthMethods(): NonNullable<AcpInitializeResult['authMethods']> {
      return this.initResult?.authMethods ?? [];
   }

   /** Whether the connected worker advertises ACP logout support. */
   supportsLogout(): boolean {
      return Boolean(this.initResult?.agentCapabilities?.auth?.logout);
   }

   /** Calls ACP `logout`; returns false if no worker is running or the call fails. */
   async logout(): Promise<boolean> {
      if (!this.transport?.alive) return false;
      try {
         await this.request('logout', {});
         return true;
      } catch {
         return false;
      }
   }

   /**
    * Creates a session rooted at `cwd` (plus optional additional directories).
    * The returned session's roots are registered for host filesystem checks.
    */
   async newSession(cwd: string, additionalDirectories?: string[]): Promise<AcpNewSessionResult> {
      const transport = this.transport;
      const res = await this.request<AcpNewSessionResult>('session/new', {
         cwd,
         mcpServers: [],
         ...(additionalDirectories && additionalDirectories.length > 0
            ? { additionalDirectories }
            : {}),
      });
      if (transport) {
         this.registerSessionRoots(transport, res.sessionId, [
            cwd,
            ...(additionalDirectories ?? []),
         ]);
      }
      return res;
   }

   /**
    * Loads or resumes an existing session rooted at `cwd` and registers its
    * workspace roots for host filesystem checks.
    */
   async loadSession(sessionId: string, cwd: string): Promise<AcpNewSessionResult> {
      const caps = this.initResult?.agentCapabilities;
      const transport = this.transport;
      if (caps?.loadSession) {
         const res = await this.request<Omit<AcpNewSessionResult, 'sessionId'>>('session/load', {
            sessionId,
            cwd,
            mcpServers: [],
         });
         if (transport) this.registerSessionRoots(transport, sessionId, [cwd]);
         return { sessionId, ...res };
      }
      const res = await this.request<Omit<AcpNewSessionResult, 'sessionId'>>('session/resume', {
         sessionId,
         cwd,
         mcpServers: [],
      });
      if (transport) this.registerSessionRoots(transport, sessionId, [cwd]);
      return { sessionId, ...res };
   }

   /** Forks a session rooted at `cwd` and registers the forked session's root. */
   async forkSession(sessionId: string, cwd: string): Promise<AcpNewSessionResult> {
      const transport = this.transport;
      const res = await this.request<AcpNewSessionResult>('session/fork', {
         sessionId,
         cwd,
         mcpServers: [],
      });
      if (transport) this.registerSessionRoots(transport, res.sessionId, [cwd]);
      return res;
   }

   /** Closes an active session when supported and clears its registered roots. */
   async closeSession(sessionId: string): Promise<void> {
      const caps = this.initResult?.agentCapabilities?.sessionCapabilities;
      if (!caps?.close) return;
      const transport = this.transport;
      try {
         await this.request('session/close', { sessionId });
         transport?.sessionRoots.delete(sessionId);
      } catch {
         // ignore if worker already retired
      }
   }

   /** Deletes a session and clears its registered roots. */
   async deleteSession(sessionId: string): Promise<void> {
      const transport = this.transport;
      await this.request('session/delete', { sessionId });
      transport?.sessionRoots.delete(sessionId);
   }

   /** Lists sessions, optionally filtered by `cwd`. */
   async listSessions(cwd?: string): Promise<AcpListSessionsResult> {
      return this.request<AcpListSessionsResult>('session/list', cwd ? { cwd } : {});
   }

   /** Calls ACP `session/set_mode`. */
   async setMode(sessionId: string, modeId: string): Promise<void> {
      await this.request('session/set_mode', { sessionId, modeId });
   }

   /** Calls ACP `session/set_model`. */
   async setModel(sessionId: string, modelId: string): Promise<void> {
      await this.request('session/set_model', { sessionId, modelId });
   }

   /** Calls ACP `session/set_config_option` for a select or boolean option. */
   async setConfigOption(
      sessionId: string,
      configId: string,
      value: string | boolean
   ): Promise<{ configOptions?: AcpNewSessionResult['configOptions'] }> {
      const params =
         typeof value === 'boolean'
            ? { sessionId, configId, type: 'boolean', value }
            : { sessionId, configId, value };
      return this.request('session/set_config_option', params);
   }

   /** Sends a `session/prompt` turn and resolves with its stop reason. */
   async prompt(sessionId: string, prompt: AcpContentBlock[]): Promise<AcpPromptResult> {
      return this.request<AcpPromptResult>('session/prompt', {
         sessionId,
         prompt,
      });
   }

   /**
    * Requests cancellation of `sessionId`'s turn and immediately settles any
    * pending permission requests belonging to that session with a `cancelled`
    * outcome. Other sessions' permission requests are left untouched.
    */
   cancel(sessionId: string): void {
      const transport = this.transport;
      if (!transport?.alive) return;
      this.notify('session/cancel', { sessionId });

      if (transport.activePermission?.params.sessionId === sessionId) {
         const active = transport.activePermission;
         transport.activePermission = null;
         this.sendPermissionOutcome(transport, active.id, { outcome: 'cancelled' });
      }

      const remaining: QueuedPermissionRequest[] = [];
      for (const item of transport.permissionQueue) {
         if (item.params.sessionId === sessionId) {
            this.sendPermissionOutcome(transport, item.id, { outcome: 'cancelled' });
         } else {
            remaining.push(item);
         }
      }
      transport.permissionQueue = remaining;
      void this.pumpPermissionQueue(transport);
   }

   /**
    * Stops the current worker, rejects all pending RPCs, cancels pending
    * permission requests, and releases the worker so {@link start} may run.
    */
   stop(): void {
      this.closed = true;
      this.initResult = null;
      const transport = this.transport;
      if (!transport) return;
      this.settlePermissionRequests(transport);
      transport.alive = false;
      transport.stopped = true;
      for (const [, pending] of transport.pending) {
         pending.reject(new Error('ACP client stopped'));
      }
      transport.pending.clear();
      try {
         (transport.proc.stdin as { end?: () => void } | null)?.end?.();
      } catch {
         // ignore
      }
      try {
         transport.proc.kill();
      } catch {
         // ignore
      }
      if (this.transport === transport) {
         this.transport = null;
      }
   }

   /**
    * Sends a JSON-RPC request to the worker. The returned promise rejects
    * immediately when no worker is running or the request cannot be written.
    */
   request<T = unknown>(method: string, params?: unknown): Promise<T> {
      const transport = this.transport;
      if (!transport?.alive) {
         return Promise.reject(new Error(`Cannot send ${method}: ACP worker is not running`));
      }
      const id = ++this.nextId;
      const msg: JsonRpcRequest = {
         jsonrpc: '2.0',
         id,
         method,
         ...(params !== undefined ? { params } : {}),
      };
      return new Promise<T>((resolvePromise, reject) => {
         transport.pending.set(id, {
            resolve: resolvePromise as (v: unknown) => void,
            reject,
         });
         if (!this.sendTransportJson(transport, msg)) {
            transport.pending.delete(id);
            reject(new Error(`Failed to send ${method}: ACP worker stdin is unavailable`));
         }
      });
   }

   /** Sends a JSON-RPC notification when a worker is running; otherwise no-op. */
   notify(method: string, params?: unknown): void {
      const transport = this.transport;
      if (!transport?.alive) return;
      const msg: JsonRpcNotification = {
         jsonrpc: '2.0',
         method,
         ...(params !== undefined ? { params } : {}),
      };
      this.sendTransportJson(transport, msg);
   }

   private sendTransportJson(transport: WorkerTransport, obj: unknown): boolean {
      if (this.transport !== transport || !transport.alive) return false;
      const stdin = transport.proc.stdin;
      if (!stdin || typeof stdin === 'number') return false;
      const line = `${JSON.stringify(obj)}\n`;
      try {
         stdin.write(line);
         stdin.flush?.();
         return true;
      } catch {
         return false;
      }
   }

   private async readLineStream(
      stream: ReadableStream<Uint8Array>,
      onLine: (line: string) => void
   ): Promise<void> {
      const reader = stream.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      try {
         while (true) {
            const { done, value } = await reader.read();
            if (done) break;
            buffer += decoder.decode(value, { stream: true });
            let nl = buffer.indexOf('\n');
            while (nl !== -1) {
               const line = buffer.slice(0, nl).replace(/\r$/, '');
               buffer = buffer.slice(nl + 1);
               if (line.length > 0) {
                  try {
                     onLine(line);
                  } catch {
                     // ignore a malformed frame without dropping the stream
                  }
               }
               nl = buffer.indexOf('\n');
            }
         }
         if (buffer.trim().length > 0) {
            try {
               onLine(buffer.trim());
            } catch {
               // ignore final malformed frame
            }
         }
      } catch {
         // stream closed
      } finally {
         reader.releaseLock();
      }
   }

   private handleStdoutLine(transport: WorkerTransport, line: string): void {
      let parsed: unknown;
      try {
         parsed = JSON.parse(line);
      } catch {
         return;
      }
      if (!isRecord(parsed)) return;
      const msg = parsed;
      const hasMethod = typeof msg.method === 'string';
      const hasId = isJsonRpcId(msg.id);

      // Response to our outgoing request
      if (hasId && !hasMethod) {
         const pending = transport.pending.get(msg.id as JsonRpcId);
         if (!pending) return;
         transport.pending.delete(msg.id as JsonRpcId);
         if (isRecord(msg.error)) {
            const message =
               typeof msg.error.message === 'string' ? msg.error.message : 'Unknown error';
            const code = typeof msg.error.code === 'number' ? msg.error.code : -32603;
            pending.reject(new Error(`${message} (${code})`));
         } else {
            pending.resolve(msg.result);
         }
         return;
      }

      // Incoming notification from agent
      if (hasMethod && !hasId) {
         if (msg.method === 'session/update' && isRecord(msg.params)) {
            const p = msg.params;
            if (typeof p.sessionId === 'string' && isRecord(p.update)) {
               this.opts.onSessionUpdate(p.sessionId, p.update as unknown as AcpSessionUpdate);
            }
         }
         return;
      }

      // Incoming request from agent (e.g. session/request_permission, fs/*)
      if (hasMethod && hasId) {
         const req: JsonRpcRequest = {
            jsonrpc: '2.0',
            id: msg.id as JsonRpcId,
            method: msg.method as string,
            ...(msg.params !== undefined ? { params: msg.params } : {}),
         };
         void this.handleAgentRequest(transport, req);
      }
   }

   private registerSessionRoots(
      transport: WorkerTransport,
      sessionId: string,
      roots: string[]
   ): void {
      const rootSet = new Set<string>();
      for (const root of roots) {
         if (typeof root === 'string' && root.trim().length > 0 && isAbsolute(root)) {
            rootSet.add(resolve(root));
         }
      }
      if (rootSet.size > 0) {
         transport.sessionRoots.set(sessionId, rootSet);
      }
   }

   private async assertPathInSessionRoots(
      transport: WorkerTransport,
      sessionId: string,
      rawPath: string
   ): Promise<string> {
      if (!isAbsolute(rawPath)) {
         throw new AcpHostError(-32602, `Path must be absolute: ${rawPath}`);
      }
      const roots = transport.sessionRoots.get(sessionId);
      if (!roots || roots.size === 0) {
         throw new AcpHostError(-32000, `No workspace roots registered for session ${sessionId}`);
      }
      const target = await canonicalizeForScope(rawPath);
      if (!target) {
         throw new AcpHostError(-32000, `Access denied: cannot resolve path ${rawPath}`);
      }
      for (const root of roots) {
         const canonicalRoot = await canonicalizeForScope(root);
         if (canonicalRoot && isPathInsideRoot(target, canonicalRoot)) {
            return target;
         }
      }
      throw new AcpHostError(
         -32000,
         `Access denied: ${rawPath} is outside the workspace roots for session ${sessionId}`
      );
   }

   private enqueuePermissionRequest(
      transport: WorkerTransport,
      id: JsonRpcId,
      params: AcpRequestPermissionParams
   ): void {
      transport.permissionQueue.push({ id, params });
      void this.pumpPermissionQueue(transport);
   }

   private async pumpPermissionQueue(transport: WorkerTransport): Promise<void> {
      if (!transport.alive || this.transport !== transport) return;
      if (transport.activePermission) return;
      const next = transport.permissionQueue.shift();
      if (!next) return;
      transport.activePermission = next;
      let outcome: PermissionOutcome;
      try {
         outcome = await this.opts.onPermissionRequest(next.params);
      } catch {
         outcome = { outcome: 'cancelled' };
      }
      if (this.transport !== transport || !transport.alive) return;
      if (transport.activePermission !== next) return;
      transport.activePermission = null;
      this.sendPermissionOutcome(transport, next.id, outcome);
      void this.pumpPermissionQueue(transport);
   }

   private sendPermissionOutcome(
      transport: WorkerTransport,
      id: JsonRpcId,
      outcome: PermissionOutcome
   ): void {
      this.sendTransportJson(transport, {
         jsonrpc: '2.0',
         id,
         result: { outcome },
      });
   }

   private settlePermissionRequests(transport: WorkerTransport): void {
      const pending: QueuedPermissionRequest[] = [];
      if (transport.activePermission) pending.push(transport.activePermission);
      pending.push(...transport.permissionQueue);
      transport.activePermission = null;
      transport.permissionQueue = [];
      for (const item of pending) {
         this.sendPermissionOutcome(transport, item.id, { outcome: 'cancelled' });
      }
   }

   private sendAgentError(
      transport: WorkerTransport,
      id: JsonRpcId,
      code: number,
      message: string
   ): void {
      this.sendTransportJson(transport, {
         jsonrpc: '2.0',
         id,
         error: { code, message },
      });
   }

   private async handleAgentRequest(
      transport: WorkerTransport,
      req: JsonRpcRequest
   ): Promise<void> {
      try {
         if (req.method === 'session/request_permission') {
            if (
               !isRecord(req.params) ||
               typeof req.params.sessionId !== 'string' ||
               !Array.isArray(req.params.options)
            ) {
               throw new AcpHostError(-32602, 'Invalid session/request_permission params');
            }
            this.enqueuePermissionRequest(
               transport,
               req.id,
               req.params as unknown as AcpRequestPermissionParams
            );
            return;
         }

         if (req.method === 'fs/read_text_file') {
            const p = req.params;
            if (!isRecord(p) || typeof p.sessionId !== 'string' || typeof p.path !== 'string') {
               throw new AcpHostError(-32602, 'Invalid fs/read_text_file params');
            }
            const target = await this.assertPathInSessionRoots(transport, p.sessionId, p.path);
            const lineRaw = p.line;
            if (
               lineRaw !== undefined &&
               lineRaw !== null &&
               (typeof lineRaw !== 'number' || !Number.isInteger(lineRaw) || lineRaw < 1)
            ) {
               throw new AcpHostError(-32602, 'line must be a positive integer');
            }
            const limitRaw = p.limit;
            if (
               limitRaw !== undefined &&
               limitRaw !== null &&
               (typeof limitRaw !== 'number' || !Number.isInteger(limitRaw) || limitRaw < 0)
            ) {
               throw new AcpHostError(-32602, 'limit must be a non-negative integer');
            }
            const full = await readFile(target, 'utf8');
            let content = full;
            if (lineRaw != null || limitRaw != null) {
               const lines = splitInclusiveLines(full);
               const start = lineRaw != null ? Math.max(0, lineRaw - 1) : 0;
               const end = limitRaw != null ? start + limitRaw : lines.length;
               content = lines.slice(start, end).join('');
            }
            this.sendTransportJson(transport, {
               jsonrpc: '2.0',
               id: req.id,
               result: { content },
            });
            return;
         }

         if (req.method === 'fs/write_text_file') {
            const p = req.params;
            if (
               !isRecord(p) ||
               typeof p.sessionId !== 'string' ||
               typeof p.path !== 'string' ||
               typeof p.content !== 'string'
            ) {
               throw new AcpHostError(-32602, 'Invalid fs/write_text_file params');
            }
            const target = await this.assertPathInSessionRoots(transport, p.sessionId, p.path);
            await mkdir(dirname(target), { recursive: true });
            await writeFile(target, p.content, 'utf8');
            this.sendTransportJson(transport, {
               jsonrpc: '2.0',
               id: req.id,
               result: {},
            });
            return;
         }

         this.sendAgentError(transport, req.id, -32601, `Method not implemented: ${req.method}`);
      } catch (err) {
         const code = err instanceof AcpHostError ? err.code : -32603;
         this.sendAgentError(
            transport,
            req.id,
            code,
            err instanceof Error ? err.message : String(err)
         );
      }
   }
}
