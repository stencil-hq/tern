import { createHash } from 'node:crypto';

/** Environment variable carrying the per-terminal OSC 7577 authentication token. */
export const OSC7577_TOKEN_ENV = 'OSC7577_TOKEN';

/** Protocol minimum sequence limit that every terminal accepts. */
export const OSC7577_MAX_BYTES = 2048;

export interface Osc7577ReportOptions {
   pid?: number;
   now?: number;
   platform?: NodeJS.Platform;
}

function hasControlChars(value: string): boolean {
   for (let i = 0; i < value.length; i += 1) {
      const code = value.charCodeAt(i);
      if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
   }
   return false;
}

/**
 * Returns a copy of `source` without the OSC 7577 resume token.
 * Subprocess boundaries must strip it so only this process can update its
 * pane's resume record.
 */
export function subprocessEnv(source: NodeJS.ProcessEnv = process.env): Record<string, string> {
   const env: Record<string, string> = {};
   for (const [key, value] of Object.entries(source)) {
      if (key === OSC7577_TOKEN_ENV || value === undefined) continue;
      env[key] = value;
   }
   return env;
}

function isAbsoluteForPlatform(value: string, platform: NodeJS.Platform): boolean {
   if (platform === 'win32') {
      return /^[A-Za-z]:[\\/]/.test(value) || /^\\\\[^\\]/.test(value) || value.startsWith('//');
   }
   return value.startsWith('/');
}

function isValidProgram(arg0: string, platform: NodeJS.Platform): boolean {
   if (!arg0 || hasControlChars(arg0)) return false;
   if (isAbsoluteForPlatform(arg0, platform)) return true;
   const hasSeparator = platform === 'win32' ? /[\\/:]/.test(arg0) : arg0.includes('/');
   return !hasSeparator && !arg0.startsWith('-') && arg0 !== '.' && arg0 !== '..';
}

function encodeArg(value: string): string {
   return Buffer.from(value, 'utf8').toString('base64');
}

function signOsc7577Report(body: string, token: string): string {
   const mac = createHash('sha256').update(`${body}:${token}`).digest('hex');
   return `\x1b]7577;${body}:mac=${mac}\x1b\\`;
}

/**
 * Builds an authenticated OSC 7577 `Set` report telling Tern how to relaunch
 * the program (`argv`, optional absolute `cwd`) after a daemon or machine restart.
 */
export function buildOsc7577ResumeReport(
   argv: readonly string[],
   cwd: string | null | undefined,
   token: string,
   options: Osc7577ReportOptions = {}
): string | null {
   const pid = options.pid ?? process.pid;
   const now = options.now ?? Math.floor(Date.now() / 1000);
   const platform = options.platform ?? process.platform;
   if (!token || !Number.isInteger(pid) || pid <= 0 || !Number.isInteger(now) || now <= 0) {
      return null;
   }
   if (argv.length === 0 || argv.length > 256) return null;
   if (!isValidProgram(argv[0]!, platform)) return null;
   if (argv.some(arg => hasControlChars(arg))) return null;

   let body = `pid=${pid}:time=${now}:argv=${argv.map(encodeArg).join(',')}`;
   if (cwd && !hasControlChars(cwd) && isAbsoluteForPlatform(cwd, platform)) {
      body += `:cwd=${encodeArg(cwd)}`;
   }
   const seq = signOsc7577Report(body, token);
   return Buffer.byteLength(seq, 'utf8') <= OSC7577_MAX_BYTES ? seq : null;
}

/** Builds an authenticated OSC 7577 `Clear` report removing this process's resume record. */
export function buildOsc7577ClearReport(
   token: string,
   options: Osc7577ReportOptions = {}
): string | null {
   const pid = options.pid ?? process.pid;
   const now = options.now ?? Math.floor(Date.now() / 1000);
   if (!token || !Number.isInteger(pid) || pid <= 0 || !Number.isInteger(now) || now <= 0) {
      return null;
   }
   return signOsc7577Report(`pid=${pid}:time=${now}:clear=1`, token);
}
