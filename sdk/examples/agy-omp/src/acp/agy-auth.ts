import { subprocessEnv } from './resume-protocol.ts';

/** Result of `agy login --status` parsed for display. */
export interface AgyAuthStatus {
   signedIn: boolean;
   detail: string;
   error?: string;
}

/** Result of a non-interactive `agy login` or `agy logout` invocation. */
export interface AgyAuthCommandResult {
   ok: boolean;
   exitCode: number;
   stdout: string;
   stderr: string;
   urls: string[];
   summary: string;
}

const URL_REGEX = /https?:\/\/[^\s<>"')]+/gi;
const GLOG_LINE_REGEX = /^[IWEF]\d{4}\s+\d{2}:\d{2}:\d{2}/;

function resolveBinCommand(binary: string): string[] {
   return /\.(ts|js|mjs)$/i.test(binary) ? [process.execPath, 'run', binary] : [binary];
}

export function extractAuthUrls(text: string): string[] {
   const seen = new Set<string>();
   const urls: string[] = [];
   for (const match of text.matchAll(URL_REGEX)) {
      const cleaned = match[0].replace(/[.,;!?)\]]+$/, '');
      if (cleaned && !seen.has(cleaned)) {
         seen.add(cleaned);
         urls.push(cleaned);
      }
   }
   return urls;
}

function summarizeOutput(stdout: string, stderr: string, fallback: string): string {
   const lines = `${stdout}\n${stderr}`
      .split(/\r?\n/)
      .map(l => l.trim())
      .filter(Boolean);
   if (lines.length === 0) return fallback;
   const clean = lines.filter(l => !GLOG_LINE_REGEX.test(l));
   const picked = clean.length > 0 ? clean : lines;
   return picked.join('\n').slice(0, 400);
}

async function readTextStream(
   stream: ReadableStream<Uint8Array>,
   onChunk?: (chunk: string) => void
): Promise<string> {
   const reader = stream.getReader();
   const decoder = new TextDecoder();
   let acc = '';
   try {
      while (true) {
         const { done, value } = await reader.read();
         if (done) break;
         const chunk = decoder.decode(value, { stream: true });
         if (chunk) {
            acc += chunk;
            onChunk?.(chunk);
         }
      }
      const tail = decoder.decode();
      if (tail) {
         acc += tail;
         onChunk?.(tail);
      }
   } catch {
      // stream closed
   } finally {
      reader.releaseLock();
   }
   return acc;
}

async function runAuthCliProcess(
   subArgs: string[],
   opts: {
      binary?: string;
      timeoutMs: number;
      onChunk?: (chunk: string, source: 'stdout' | 'stderr') => void;
   }
): Promise<{
   stdout: string;
   stderr: string;
   exitCode: number;
   timedOut: boolean;
   spawnError?: string;
}> {
   const bin = opts.binary ?? 'agy';
   const cmd = [...resolveBinCommand(bin), ...subArgs];
   let proc: ReturnType<typeof Bun.spawn> | null = null;
   let timer: ReturnType<typeof setTimeout> | null = null;

   try {
      proc = Bun.spawn(cmd, {
         stdin: 'ignore',
         stdout: 'pipe',
         stderr: 'pipe',
         env: subprocessEnv(),
      });

      const timeoutPromise = new Promise<'timeout'>(resolve => {
         timer = setTimeout(() => resolve('timeout'), opts.timeoutMs);
      });

      let liveOut = '';
      let liveErr = '';
      const runPromise = Promise.all([
         readTextStream(proc.stdout as ReadableStream<Uint8Array>, c => {
            liveOut += c;
            opts.onChunk?.(c, 'stdout');
         }),
         readTextStream(proc.stderr as ReadableStream<Uint8Array>, c => {
            liveErr += c;
            opts.onChunk?.(c, 'stderr');
         }),
         proc.exited,
      ]);

      const raced = await Promise.race([runPromise, timeoutPromise]);
      if (raced === 'timeout') {
         try {
            proc.kill();
         } catch {
            // ignore
         }
         return {
            stdout: liveOut,
            stderr: liveErr,
            exitCode: 124,
            timedOut: true,
         };
      }

      const [stdout, stderr, exitCode] = raced;
      return { stdout, stderr, exitCode, timedOut: false };
   } catch (err) {
      return {
         stdout: '',
         stderr: '',
         exitCode: 1,
         timedOut: false,
         spawnError: err instanceof Error ? err.message : String(err),
      };
   } finally {
      if (timer) clearTimeout(timer);
   }
}

export async function checkAgyAuthStatus(opts?: {
   binary?: string;
   timeoutMs?: number;
}): Promise<AgyAuthStatus> {
   const timeoutMs = opts?.timeoutMs ?? 10_000;
   const res = await runAuthCliProcess(['login', '--status'], {
      binary: opts?.binary,
      timeoutMs,
   });

   if (res.spawnError) {
      return { signedIn: false, detail: res.spawnError, error: res.spawnError };
   }
   if (res.timedOut) {
      const msg = `Timed out after ${Math.round(timeoutMs / 1000)}s checking auth status.`;
      return { signedIn: false, detail: msg, error: msg };
   }

   const signedIn = res.exitCode === 0;
   const detail = summarizeOutput(
      res.stdout,
      res.stderr,
      signedIn ? 'Signed in to Antigravity' : `Not signed in (exit code ${res.exitCode})`
   );
   return {
      signedIn,
      detail,
      ...(!signedIn ? { error: detail } : {}),
   };
}

export async function runAgyLogout(opts?: {
   binary?: string;
   timeoutMs?: number;
}): Promise<AgyAuthCommandResult> {
   const timeoutMs = opts?.timeoutMs ?? 15_000;
   const res = await runAuthCliProcess(['logout'], {
      binary: opts?.binary,
      timeoutMs,
   });
   const urls = extractAuthUrls(`${res.stdout}\n${res.stderr}`);
   if (res.spawnError) {
      return {
         ok: false,
         exitCode: 1,
         stdout: res.stdout,
         stderr: res.stderr,
         urls,
         summary: res.spawnError,
      };
   }
   if (res.timedOut) {
      return {
         ok: false,
         exitCode: 124,
         stdout: res.stdout,
         stderr: res.stderr,
         urls,
         summary: `Timed out after ${Math.round(timeoutMs / 1000)}s running logout.`,
      };
   }
   const ok = res.exitCode === 0;
   const summary = summarizeOutput(
      res.stdout,
      res.stderr,
      ok ? 'Signed out of Antigravity.' : `Logout failed (exit code ${res.exitCode}).`
   );
   return {
      ok,
      exitCode: res.exitCode,
      stdout: res.stdout,
      stderr: res.stderr,
      urls,
      summary,
   };
}

export async function runAgyLogin(opts?: {
   binary?: string;
   noBrowser?: boolean;
   timeoutMs?: number;
   onUrl?: (url: string) => void;
}): Promise<AgyAuthCommandResult> {
   const timeoutMs = opts?.timeoutMs ?? 180_000;
   const seenUrls = new Set<string>();
   const buffers: Record<'stdout' | 'stderr', string> = { stdout: '', stderr: '' };
   const emitUrls = (text: string) => {
      for (const url of extractAuthUrls(text)) {
         if (!seenUrls.has(url)) {
            seenUrls.add(url);
            opts?.onUrl?.(url);
         }
      }
   };

   const res = await runAuthCliProcess(['login', ...(opts?.noBrowser ? ['--no-browser'] : [])], {
      binary: opts?.binary,
      timeoutMs,
      onChunk: (chunk, source) => {
         const combined = buffers[source] + chunk;
         const lines = combined.split(/\r?\n/);
         buffers[source] = lines.pop() ?? '';
         for (const line of lines) emitUrls(line);
      },
   });

   // Flush any partial line left on each stream after exit.
   emitUrls(buffers.stdout);
   emitUrls(buffers.stderr);
   buffers.stdout = '';
   buffers.stderr = '';

   emitUrls(`${res.stdout}\n${res.stderr}`);
   const urls = [...seenUrls];

   if (res.spawnError) {
      return {
         ok: false,
         exitCode: 1,
         stdout: res.stdout,
         stderr: res.stderr,
         urls,
         summary: res.spawnError,
      };
   }
   if (res.timedOut) {
      return {
         ok: false,
         exitCode: 124,
         stdout: res.stdout,
         stderr: res.stderr,
         urls,
         summary: `Sign-in timed out after ${Math.round(timeoutMs / 1000)}s.`,
      };
   }
   const ok = res.exitCode === 0;
   const summary = summarizeOutput(
      res.stdout,
      res.stderr,
      ok ? 'Signed in to Antigravity.' : `Sign-in failed (exit code ${res.exitCode}).`
   );
   return {
      ok,
      exitCode: res.exitCode,
      stdout: res.stdout,
      stderr: res.stderr,
      urls,
      summary,
   };
}

export async function runInteractiveAuthSubcommand(
   subcommand: 'login' | 'logout',
   extraArgs: string[],
   binary = 'agy'
): Promise<number> {
   const cmd = [...resolveBinCommand(binary), subcommand, ...extraArgs];
   const proc = Bun.spawn(cmd, {
      stdin: 'inherit',
      stdout: 'inherit',
      stderr: 'inherit',
      env: subprocessEnv(),
   });
   return proc.exited;
}
