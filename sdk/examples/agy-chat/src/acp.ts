/**
 * A small Agent Client Protocol client: spawn `agy acp`, speak JSON-RPC over
 * stdio, and hand its session updates and permission requests to the caller.
 */
import { readFile, writeFile } from 'node:fs/promises';

export interface AcpTextBlock {
   readonly type: 'text';
   readonly text: string;
}

/** One block of a prompt; this example sends text only. */
export type AcpContentBlock = AcpTextBlock;

export interface AcpToolCall {
   readonly toolCallId: string;
   readonly title?: string | null | undefined;
   readonly kind?: string | null | undefined;
   readonly status?: string | null | undefined;
}

export interface AcpPermissionOption {
   readonly optionId: string;
   readonly name: string;
   readonly kind: string;
}

export interface AcpRequestPermissionParams {
   readonly toolCall: AcpToolCall;
   readonly options: readonly AcpPermissionOption[];
}

/** What this example reads from an ACP `session/update` notification. */
export interface AcpSessionUpdate {
   readonly sessionUpdate: string;
   readonly content?: AcpContentBlock | undefined;
   readonly toolCallId?: string | undefined;
   readonly title?: string | null | undefined;
   readonly kind?: string | null | undefined;
   readonly status?: string | null | undefined;
}

export type AcpPermissionOutcome =
   | { readonly outcome: 'selected'; readonly optionId: string }
   | { readonly outcome: 'cancelled' };

/** The tool call actions an approval panel sends. */
export type PermissionAnswer = 'allow' | 'always' | 'deny';

/**
 * Picks the ACP permission option that answers an approval action. `allow`
 * prefers a one-time allow, `always` an allow for the session or always, and
 * `deny` a reject. When the agent offers no option of that kind the first
 * option on that side answers; with no reject option, a deny cancels.
 */
export function permissionOutcome(
   options: readonly AcpPermissionOption[],
   answer: PermissionAnswer
): AcpPermissionOutcome {
   const allowOnce =
      options.find(o => o.kind === 'allow_once') ?? options.find(o => !o.kind.startsWith('reject'));
   const allowAlways = options.find(o => o.kind === 'allow_always');
   const reject =
      options.find(o => o.kind === 'reject_once') ?? options.find(o => o.kind.startsWith('reject'));
   if (answer === 'deny') {
      return reject ? { outcome: 'selected', optionId: reject.optionId } : { outcome: 'cancelled' };
   }
   const chosen = answer === 'always' ? (allowAlways ?? allowOnce) : allowOnce;
   return chosen ? { outcome: 'selected', optionId: chosen.optionId } : { outcome: 'cancelled' };
}

/** The labels of the agent's options for an approval panel's three buttons. */
export function permissionLabels(options: readonly AcpPermissionOption[]): {
   readonly allow: string;
   readonly always: string | false;
   readonly deny: string;
} {
   const allow =
      options.find(o => o.kind === 'allow_once') ?? options.find(o => !o.kind.startsWith('reject'));
   const always = options.find(o => o.kind === 'allow_always');
   const deny =
      options.find(o => o.kind === 'reject_once') ?? options.find(o => o.kind.startsWith('reject'));
   return {
      allow: allow?.name ?? 'Allow',
      always: always ? always.name : false,
      deny: deny?.name ?? 'Deny',
   };
}

export interface AcpClientOptions {
   /** The agent executable; `agy` by default. */
   readonly binary?: string;
   /** Its arguments before the session; `acp --process-per-session` by default. */
   readonly args?: readonly string[];
   readonly cwd: string;
   readonly onUpdate: (sessionId: string, update: AcpSessionUpdate) => void;
   /** Answers an agent's permission request; the promise settles its ACP response. */
   readonly onPermission: (params: AcpRequestPermissionParams) => Promise<AcpPermissionOutcome>;
   readonly onStderr?: (line: string) => void;
   readonly onExit?: (code: number | null) => void;
}

interface PendingRequest {
   readonly resolve: (value: unknown) => void;
   readonly reject: (error: Error) => void;
}

interface JsonRpcRequest {
   readonly jsonrpc: '2.0';
   readonly id: number;
   readonly method: string;
   readonly params?: unknown;
}

interface AcpInitializeResult {
   readonly authMethods?: readonly { readonly id: string; readonly name?: string }[];
}

export const DEFAULT_AGY_ARGS = ['acp', '--process-per-session'] as const;

/** One `agy acp` process and the JSON-RPC requests over its stdio. */
export class AcpClient {
   #proc: Bun.PipedSubprocess | null = null;
   #nextId = 0;
   #pending = new Map<number, PendingRequest>();
   #closed = false;
   #opts: AcpClientOptions;

   constructor(opts: AcpClientOptions) {
      this.#opts = opts;
   }

   /** Spawns the agent and runs `initialize` (and `authenticate` when it asks). */
   async start(): Promise<void> {
      this.#closed = false;
      const binary = this.#opts.binary ?? 'agy';
      const args = this.#opts.args ?? DEFAULT_AGY_ARGS;
      const proc = Bun.spawn([binary, ...args], {
         cwd: this.#opts.cwd,
         stdin: 'pipe',
         stdout: 'pipe',
         stderr: 'pipe',
         env: process.env,
      });
      this.#proc = proc;
      void this.#readLines(proc.stdout, line => this.#handleLine(line));
      void this.#readLines(proc.stderr, line => this.#opts.onStderr?.(line));
      void proc.exited.then(code => {
         if (this.#proc !== proc) return;
         this.#proc = null;
         const error = new Error(`agy acp exited with code ${code}`);
         for (const pending of this.#pending.values()) pending.reject(error);
         this.#pending.clear();
         if (!this.#closed) this.#opts.onExit?.(code);
      });

      const initialized = await this.#request<AcpInitializeResult>('initialize', {
         protocolVersion: 1,
         clientCapabilities: {
            fs: { readTextFile: true, writeTextFile: true },
         },
         clientInfo: {
            name: 'agy-chat',
            title: 'Antigravity chat',
            version: '0.1.0',
         },
      });
      const authMethod = initialized.authMethods?.[0]?.id;
      if (authMethod) {
         try {
            await this.#request('authenticate', { methodId: authMethod });
         } catch {
            // A missing sign-in shows up as an agent error on the first prompt.
         }
      }
   }

   async newSession(cwd: string): Promise<{ readonly sessionId: string }> {
      return this.#request<{ readonly sessionId: string }>('session/new', {
         cwd,
         mcpServers: [],
      });
   }

   prompt(sessionId: string, text: string): Promise<{ readonly stopReason?: string }> {
      const prompt: AcpContentBlock[] = [{ type: 'text', text }];
      return this.#request<{ readonly stopReason?: string }>('session/prompt', {
         sessionId,
         prompt,
      });
   }

   cancel(sessionId: string): void {
      const proc = this.#proc;
      if (proc)
         this.#write(proc, { jsonrpc: '2.0', method: 'session/cancel', params: { sessionId } });
   }

   /** Ends the agent process; pending requests reject and pending permissions settle. */
   stop(): void {
      this.#closed = true;
      const proc = this.#proc;
      this.#proc = null;
      for (const pending of this.#pending.values()) pending.reject(new Error('agy acp stopped'));
      this.#pending.clear();
      if (!proc) return;
      try {
         proc.stdin.end();
      } catch {
         // already closed
      }
      try {
         proc.kill();
      } catch {
         // already exited
      }
   }

   #request<T>(method: string, params?: unknown): Promise<T> {
      const proc = this.#proc;
      if (!proc) return Promise.reject(new Error('agy acp is not running'));
      const id = ++this.#nextId;
      const message: JsonRpcRequest = {
         jsonrpc: '2.0',
         id,
         method,
         ...(params !== undefined ? { params } : {}),
      };
      const { promise, resolve, reject } = Promise.withResolvers<unknown>();
      this.#pending.set(id, {
         resolve: value => resolve(value),
         reject,
      });
      this.#write(proc, message);
      return promise as Promise<T>;
   }

   #write(proc: Bun.PipedSubprocess, message: unknown): void {
      try {
         proc.stdin.write(`${JSON.stringify(message)}\n`);
         proc.stdin.flush();
      } catch {
         // the agent is gone; its exit rejects pending requests
      }
   }

   async #readLines(
      stream: ReadableStream<Uint8Array>,
      onLine: (line: string) => void
   ): Promise<void> {
      const reader = stream.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      try {
         for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            buffer += decoder.decode(value, { stream: true });
            let newline = buffer.indexOf('\n');
            while (newline !== -1) {
               const line = buffer.slice(0, newline).replace(/\r$/, '');
               buffer = buffer.slice(newline + 1);
               if (line !== '') onLine(line);
               newline = buffer.indexOf('\n');
            }
         }
         buffer += decoder.decode();
         const tail = buffer.trim();
         if (tail !== '') onLine(tail);
      } catch {
         // stream closed
      } finally {
         reader.releaseLock();
      }
   }

   #handleLine(line: string): void {
      let message: Record<string, unknown>;
      try {
         message = JSON.parse(line) as Record<string, unknown>;
      } catch {
         return;
      }
      const method = typeof message['method'] === 'string' ? message['method'] : undefined;
      const id = message['id'];
      if (method !== undefined && id !== undefined) {
         void this.#answerRequest(message as unknown as JsonRpcRequest);
         return;
      }
      if (method !== undefined) {
         if (method === 'session/update') {
            const params = message['params'] as
               | { readonly sessionId?: string; readonly update?: AcpSessionUpdate }
               | undefined;
            if (typeof params?.sessionId === 'string' && params.update) {
               this.#opts.onUpdate(params.sessionId, params.update);
            }
         }
         return;
      }
      if (typeof id !== 'number') return;
      const pending = this.#pending.get(id);
      if (!pending) return;
      this.#pending.delete(id);
      const error = message['error'] as { readonly message?: string } | undefined;
      if (error) pending.reject(new Error(error.message ?? 'ACP request failed'));
      else pending.resolve(message['result']);
   }

   async #answerRequest(request: JsonRpcRequest): Promise<void> {
      try {
         if (request.method === 'session/request_permission') {
            const params = request.params as AcpRequestPermissionParams;
            let outcome: AcpPermissionOutcome;
            try {
               outcome = await this.#opts.onPermission(params);
            } catch {
               outcome = { outcome: 'cancelled' };
            }
            this.#respond(request.id, { outcome });
            return;
         }
         if (request.method === 'fs/read_text_file') {
            const params = request.params as {
               readonly path: string;
               readonly line?: number | null;
               readonly limit?: number | null;
            };
            let content = await readFile(params.path, 'utf8');
            if (params.line || params.limit) {
               const lines = content.split('\n');
               const start = Math.max(0, (params.line ?? 1) - 1);
               content = lines
                  .slice(start, params.limit ? start + params.limit : undefined)
                  .join('\n');
            }
            this.#respond(request.id, { content });
            return;
         }
         if (request.method === 'fs/write_text_file') {
            const params = request.params as { readonly path: string; readonly content: string };
            await writeFile(params.path, params.content, 'utf8');
            this.#respond(request.id, {});
            return;
         }
         this.#send({
            jsonrpc: '2.0',
            id: request.id,
            error: { code: -32601, message: `Method not implemented: ${request.method}` },
         });
      } catch (error) {
         this.#send({
            jsonrpc: '2.0',
            id: request.id,
            error: {
               code: -32603,
               message: error instanceof Error ? error.message : String(error),
            },
         });
      }
   }

   #respond(id: number, result: unknown): void {
      this.#send({ jsonrpc: '2.0', id, result });
   }

   #send(message: unknown): void {
      const proc = this.#proc;
      if (proc) this.#write(proc, message);
   }
}
