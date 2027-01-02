import { describe, expect, test } from 'bun:test';
import { createHash } from 'node:crypto';
import {
   buildOsc7577ClearReport,
   buildOsc7577ResumeReport,
   OSC7577_MAX_BYTES,
   OSC7577_TOKEN_ENV,
   subprocessEnv,
} from '../src/acp/resume-protocol.ts';

const TOKEN = 'spec-token-0123456789abcdefghij';

function splitBodyAndMac(seq: string): { body: string; mac: string } {
   const prefix = '\x1b]7577;';
   const terminator = '\x1b\\';
   if (!seq.startsWith(prefix) || !seq.endsWith(terminator)) {
      throw new Error(`not an OSC 7577 report: ${JSON.stringify(seq)}`);
   }
   const inner = seq.slice(prefix.length, seq.length - terminator.length);
   const marker = inner.lastIndexOf(':mac=');
   if (marker < 0) throw new Error(`missing mac in OSC 7577 report: ${JSON.stringify(seq)}`);
   const body = inner.slice(0, marker);
   const mac = inner.slice(marker + ':mac='.length);
   if (!/^[0-9a-f]{64}$/.test(mac)) {
      throw new Error(`bad mac in OSC 7577 report: ${JSON.stringify(seq)}`);
   }
   return { body, mac };
}

function field(body: string, name: string): string | undefined {
   return body
      .split(':')
      .find(pair => pair.startsWith(`${name}=`))
      ?.slice(name.length + 1);
}

describe('OSC 7577 program resume reports', () => {
   test('builds a signed resume report with base64 argv and cwd', () => {
      const argv = [
         '/usr/bin/bun',
         '/repo/sdk/examples/agy-omp/src/index.ts',
         '--resume',
         'sess-1',
         '--cwd',
         '/tmp/other dir',
      ];
      const seq = buildOsc7577ResumeReport(argv, '/tmp/proj', TOKEN, {
         pid: 4242,
         now: 1_795_543_200,
         platform: 'linux',
      });
      expect(seq).not.toBeNull();
      const { body, mac } = splitBodyAndMac(seq!);
      expect(mac).toBe(createHash('sha256').update(`${body}:${TOKEN}`).digest('hex'));
      expect(field(body, 'pid')).toBe('4242');
      expect(field(body, 'time')).toBe('1795543200');
      const decodedArgv = field(body, 'argv')!
         .split(',')
         .map(part => Buffer.from(part, 'base64').toString('utf8'));
      expect(decodedArgv).toEqual(argv);
      expect(field(body, 'cwd')).toBe(Buffer.from('/tmp/proj', 'utf8').toString('base64'));
      expect(Buffer.byteLength(seq!, 'utf8')).toBeLessThanOrEqual(OSC7577_MAX_BYTES);
   });

   test('supports Windows absolute paths and omits a relative or missing cwd', () => {
      const win = buildOsc7577ResumeReport(
         ['C:\\Users\\dev\\bun.exe', 'C:\\work\\index.ts', '--resume', 'sess-win'],
         'C:\\My Projects\\app',
         TOKEN,
         { pid: 7, now: 1_795_543_200, platform: 'win32' }
      );
      expect(win).not.toBeNull();
      const { body } = splitBodyAndMac(win!);
      expect(field(body, 'argv')!.split(',')[0]).toBe(
         Buffer.from('C:\\Users\\dev\\bun.exe', 'utf8').toString('base64')
      );
      expect(field(body, 'cwd')).toBe(
         Buffer.from('C:\\My Projects\\app', 'utf8').toString('base64')
      );

      const bare = buildOsc7577ResumeReport(
         ['agy-omp', '--resume', 'sess-bare'],
         'relative/ignored',
         TOKEN,
         { pid: 8, now: 1_795_543_200, platform: 'linux' }
      );
      expect(bare).not.toBeNull();
      expect(field(splitBodyAndMac(bare!).body, 'cwd')).toBeUndefined();
   });

   test('rejects invalid programs, control characters, tokens, and oversized reports', () => {
      const base = { pid: 1, now: 1_795_543_200, platform: 'linux' as const };
      expect(buildOsc7577ResumeReport(['relative/prog'], '/tmp', TOKEN, base)).toBeNull();
      expect(buildOsc7577ResumeReport(['-flag'], '/tmp', TOKEN, base)).toBeNull();
      expect(buildOsc7577ResumeReport(['agy-omp', 'line\nbreak'], '/tmp', TOKEN, base)).toBeNull();
      expect(
         buildOsc7577ResumeReport(['agy-omp', 'c1\u0085break'], '/tmp', TOKEN, base)
      ).toBeNull();
      const c1Cwd = buildOsc7577ResumeReport(['agy-omp'], '/tmp\u009fcwd', TOKEN, base);
      expect(c1Cwd).not.toBeNull();
      expect(field(splitBodyAndMac(c1Cwd!).body, 'cwd')).toBeUndefined();
      expect(buildOsc7577ResumeReport(['agy-omp'], '/tmp', '', base)).toBeNull();
      expect(buildOsc7577ResumeReport(['agy-omp'], '/tmp', TOKEN, { ...base, pid: 0 })).toBeNull();
      expect(buildOsc7577ResumeReport([], '/tmp', TOKEN, base)).toBeNull();
      const huge = buildOsc7577ResumeReport(
         ['agy-omp', 'x'.repeat(OSC7577_MAX_BYTES)],
         '/tmp',
         TOKEN,
         base
      );
      expect(huge).toBeNull();
   });

   test('builds a signed clear report', () => {
      const seq = buildOsc7577ClearReport(TOKEN, {
         pid: 99,
         now: 1_795_543_300,
         platform: 'linux',
      });
      expect(seq).not.toBeNull();
      const { body, mac } = splitBodyAndMac(seq!);
      expect(body).toBe('pid=99:time=1795543300:clear=1');
      expect(mac).toBe(createHash('sha256').update(`${body}:${TOKEN}`).digest('hex'));
      expect(buildOsc7577ClearReport('', { pid: 99, now: 1 })).toBeNull();
   });

   test('subprocessEnv strips OSC7577_TOKEN and preserves other variables', () => {
      const env = subprocessEnv({
         PATH: '/usr/bin',
         HOME: '/home/dev',
         [OSC7577_TOKEN_ENV]: 'secret-token',
         UNDEFINED_VALUE: undefined,
      });
      expect(env[OSC7577_TOKEN_ENV]).toBeUndefined();
      expect('UNDEFINED_VALUE' in env).toBe(false);
      expect(env.PATH).toBe('/usr/bin');
      expect(env.HOME).toBe('/home/dev');
   });
});
