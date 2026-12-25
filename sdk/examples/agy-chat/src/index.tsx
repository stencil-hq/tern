#!/usr/bin/env bun
/**
 * A small Antigravity chat: spawn `agy acp`, render its session with Tern's
 * TypeScript SDK, and answer its permission requests with Tern's `tool` panel.
 */
import { resolve } from 'node:path';
import { connect, span, type Key } from '@stencil-hq/tern';
import {
   AcpClient,
   permissionLabels,
   permissionOutcome,
   type AcpPermissionOption,
   type AcpPermissionOutcome,
   type AcpRequestPermissionParams,
   type AcpSessionUpdate,
   type AcpToolCall,
   type PermissionAnswer,
} from './acp.ts';
import { editDraft, type Draft } from './draft.ts';

interface Options {
   readonly binary: string;
   readonly cwd: string;
   readonly help: boolean;
}

function parseArgs(argv: readonly string[]): Options {
   let binary = 'agy';
   let cwd = process.cwd();
   let help = false;
   for (let i = 0; i < argv.length; i++) {
      const arg = argv[i];
      if (arg === '--agy-bin' && i + 1 < argv.length) {
         binary = argv[++i] ?? binary;
      } else if (arg === '--cwd' && i + 1 < argv.length) {
         cwd = resolve(argv[++i] ?? cwd);
      } else if (arg === '-h' || arg === '--help') {
         help = true;
      }
   }
   return { binary, cwd, help };
}

function printHelp(): void {
   process.stdout.write(
      [
         'agy-chat — a small Antigravity chat drawn with the Tern TypeScript SDK',
         '',
         'Usage: agy-chat [options]',
         '',
         'Options:',
         '  --agy-bin PATH   The agy executable to run (default: agy)',
         '  --cwd DIR        Working directory for the session (default: current directory)',
         '  -h, --help       Show this help',
         '',
         'Run inside a Tern terminal pane. Enter sends, Escape cancels a turn or',
         'clears the draft, and Ctrl+C quits.',
         '',
      ].join('\n')
   );
}

type ToolStatus = 'pending' | 'running' | 'done' | 'error' | 'cancelled' | 'ask';
type Approval = 'once' | 'always' | 'denied';

interface PermissionRequest {
   readonly options: readonly AcpPermissionOption[];
   readonly resolve: (outcome: AcpPermissionOutcome) => void;
}

interface MessageEntry {
   readonly kind: 'message';
   readonly key: string;
   readonly role: 'user' | 'agent';
   text: string;
   live: boolean;
}

interface ToolEntry {
   readonly kind: 'tool';
   readonly key: string;
   readonly callId: string;
   title: string;
   toolKind: string;
   status: ToolStatus;
   approved?: Approval | undefined;
   permission?: PermissionRequest | undefined;
}

type Entry = MessageEntry | ToolEntry;
type Connection = 'connecting' | 'ready' | 'error' | 'exited';

function mapToolStatus(status: string | null | undefined): ToolStatus {
   switch (status) {
      case 'in_progress':
         return 'running';
      case 'completed':
         return 'done';
      case 'failed':
         return 'error';
      case 'cancelled':
         return 'cancelled';
      default:
         return 'pending';
   }
}

function mapToolName(kind: string): string {
   switch (kind) {
      case 'read':
         return 'read';
      case 'edit':
      case 'delete':
      case 'move':
         return 'edit';
      case 'search':
         return 'grep';
      case 'execute':
         return 'bash';
      case 'fetch':
         return 'web';
      case 'think':
         return 'think';
      default:
         return 'tool';
   }
}

const options = parseArgs(process.argv.slice(2));
if (options.help) {
   printHelp();
   process.exit(0);
}

const session = await connect({ app: 'agy-chat', version: '0.1.0' });
if (!session) {
   process.stderr.write('agy-chat needs a Tern terminal pane; run it inside Tern.\n');
   process.exit(1);
}

const cwd = options.cwd;
const entries: Entry[] = [];
const tools = new Map<string, ToolEntry>();
const draft: Draft = { text: '', cursor: 0 };
let nextEntry = 0;
let connection: Connection = 'connecting';
let sessionId: string | null = null;
let busy = false;
let activeMessage: MessageEntry | null = null;
let closed = false;
let client: AcpClient | null = null;

const surface = session.open({
   id: 'chat',
   mode: 'inline',
   title: 'Antigravity',
   chat: true,
   font: 'sans',
});

function appendMessage(role: 'user' | 'agent', text: string): MessageEntry {
   const entry: MessageEntry = {
      kind: 'message',
      key: `e${++nextEntry}`,
      role,
      text,
      live: false,
   };
   entries.push(entry);
   return entry;
}

function ensureTool(callId: string, data: AcpToolCall): ToolEntry {
   let entry = tools.get(callId);
   if (!entry) {
      entry = {
         kind: 'tool',
         key: `e${++nextEntry}`,
         callId,
         title: data.title ?? 'Tool call',
         toolKind: data.kind ?? 'other',
         status: 'pending',
      };
      entries.push(entry);
      tools.set(callId, entry);
   } else {
      if (typeof data.title === 'string' && data.title !== '') entry.title = data.title;
      if (typeof data.kind === 'string' && data.kind !== '') entry.toolKind = data.kind;
   }
   return entry;
}

function applyToolUpdate(callId: string, update: AcpSessionUpdate): void {
   const entry = ensureTool(callId, {
      toolCallId: callId,
      title: update.title,
      kind: update.kind,
      status: update.status,
   });
   if (typeof update.status !== 'string') return;
   const status = mapToolStatus(update.status);
   if (
      entry.status !== 'ask' ||
      status === 'done' ||
      status === 'error' ||
      status === 'cancelled'
   ) {
      entry.status = status;
   }
   const permission = entry.permission;
   if (permission && status !== 'pending' && status !== 'running') {
      entry.permission = undefined;
      permission.resolve({ outcome: 'cancelled' });
   }
}

function cancelPendingPermissions(): void {
   for (const entry of tools.values()) {
      const permission = entry.permission;
      if (!permission) continue;
      entry.permission = undefined;
      if (entry.status === 'ask') entry.status = 'cancelled';
      entry.approved = 'denied';
      permission.resolve({ outcome: 'cancelled' });
   }
}

function onPermission(params: AcpRequestPermissionParams): Promise<AcpPermissionOutcome> {
   const entry = ensureTool(params.toolCall.toolCallId, params.toolCall);
   if (typeof params.toolCall.title === 'string' && params.toolCall.title !== '') {
      entry.title = params.toolCall.title;
   }
   if (entry.permission) entry.permission.resolve({ outcome: 'cancelled' });
   const { promise, resolve: settle } = Promise.withResolvers<AcpPermissionOutcome>();
   entry.status = 'ask';
   entry.permission = { options: params.options, resolve: settle };
   render();
   return promise;
}

function answerPermission(callId: string, answer: PermissionAnswer): void {
   const entry = tools.get(callId);
   const permission = entry?.permission;
   if (!entry || !permission) return;
   entry.permission = undefined;
   const outcome = permissionOutcome(permission.options, answer);
   if (answer === 'deny' || outcome.outcome === 'cancelled') {
      entry.status = 'cancelled';
      entry.approved = 'denied';
   } else {
      entry.status = 'running';
      entry.approved = answer === 'always' ? 'always' : 'once';
   }
   permission.resolve(outcome);
   render();
}

function onUpdate(_sessionId: string, update: AcpSessionUpdate): void {
   switch (update.sessionUpdate) {
      case 'agent_message_chunk': {
         const text = update.content?.type === 'text' ? update.content.text : '';
         if (text === '') break;
         if (activeMessage?.live) {
            activeMessage.text += text;
         } else {
            activeMessage = appendMessage('agent', text);
            activeMessage.live = true;
         }
         break;
      }
      case 'tool_call':
      case 'tool_call_update': {
         if (activeMessage) {
            activeMessage.live = false;
            activeMessage = null;
         }
         if (typeof update.toolCallId === 'string' && update.toolCallId !== '') {
            applyToolUpdate(update.toolCallId, update);
         }
         break;
      }
      default:
         break;
   }
   render();
}

function onExit(code: number | null): void {
   connection = 'exited';
   busy = false;
   activeMessage = null;
   cancelPendingPermissions();
   appendMessage(
      'agent',
      `\`agy acp\` exited (${code ?? 'no exit code'}). Restart the example to connect again.`
   );
   render();
}

function submit(): void {
   const text = draft.text.trim();
   if (text === '' || connection !== 'ready' || busy || !sessionId || !client) return;
   draft.text = '';
   draft.cursor = 0;
   appendMessage('user', text);
   activeMessage = null;
   busy = true;
   render();
   client
      .prompt(sessionId, text)
      .then(() => {
         if (activeMessage) {
            activeMessage.live = false;
            activeMessage = null;
         }
         cancelPendingPermissions();
      })
      .catch((error: unknown) => {
         if (activeMessage) {
            activeMessage.live = false;
            activeMessage = null;
         }
         appendMessage(
            'agent',
            `**Error:** ${error instanceof Error ? error.message : String(error)}`
         );
      })
      .finally(() => {
         busy = false;
         render();
      });
}

function renderEntry(entry: Entry) {
   if (entry.kind === 'message') {
      if (entry.role === 'user') {
         return (
            <card key={entry.key} head="You" tone="user">
               <md key="text">{entry.text}</md>
            </card>
         );
      }
      return (
         <card key={entry.key} head="Antigravity">
            <md key="text" stream={entry.live}>
               {entry.text}
            </md>
         </card>
      );
   }
   const permission = entry.permission;
   const labels = permission ? permissionLabels(permission.options) : null;
   return (
      <tool
         key={entry.key}
         name={mapToolName(entry.toolKind)}
         title={entry.title}
         status={entry.status}
         {...(entry.approved !== undefined ? { approved: entry.approved } : {})}
         {...(permission && labels
            ? {
                 confirm: 'card' as const,
                 ask: labels,
                 onAction: {
                    allow: () => answerPermission(entry.callId, 'allow'),
                    always: () => answerPermission(entry.callId, 'always'),
                    deny: () => answerPermission(entry.callId, 'deny'),
                 },
              }
            : {})}
      />
   );
}

function view() {
   const pendingApproval = entries.some(e => e.kind === 'tool' && e.status === 'ask');
   const state =
      connection === 'connecting'
         ? 'Starting agy acp…'
         : connection === 'error'
           ? 'Not connected'
           : connection === 'exited'
             ? 'agy acp exited'
             : pendingApproval
               ? 'Waiting for approval'
               : busy
                 ? 'Working…'
                 : 'Ready';
   const canSend = connection === 'ready' && !busy && draft.text.trim() !== '';
   const main = (
      <col key="transcript" gap="sm">
         {entries.length === 0 ? (
            <col key="welcome" gap="xs" align="center" grow={1}>
               <text key="title">{span('Antigravity', 'strong')}</text>
               <text key="hint">{span('Ask about this folder or request an edit.', 'muted')}</text>
               <text key="cwd">{span(cwd, 'path')}</text>
            </col>
         ) : (
            entries.map(renderEntry)
         )}
      </col>
   );
   return {
      main,
      dock: (
         <col gap="sm">
            <editor
               key="editor"
               text={draft.text}
               cursor={draft.cursor}
               placeholder="Message Antigravity…"
               prompt="> "
               variant="field"
               maxLines={8}
               readonly={connection !== 'ready'}
               buttons={[
                  {
                     act: 'send',
                     icon: 'send',
                     title: 'Send',
                     variant: 'primary',
                     keys: ['enter'],
                     disabled: !canSend,
                  },
               ]}
               onAction={{ send: submit }}
            />
            <status key="status">
               <seg key="state">{state}</seg>
               <seg key="keys" side="right">
                  {pendingApproval ? 'Enter allow · Esc cancel' : 'Enter send · Esc cancel'}
               </seg>
            </status>
         </col>
      ),
   };
}

function render(): void {
   if (closed) return;
   surface.render(view());
}

async function startAgent(): Promise<void> {
   const agent = new AcpClient({
      binary: options.binary,
      cwd,
      onUpdate,
      onPermission,
      onExit,
   });
   client = agent;
   try {
      await agent.start();
      const created = await agent.newSession(cwd);
      sessionId = created.sessionId;
      connection = 'ready';
      render();
   } catch (error) {
      connection = 'error';
      appendMessage(
         'agent',
         `**Could not start agy acp:** ${error instanceof Error ? error.message : String(error)}`
      );
      render();
   }
}

function stopAgent(): void {
   client?.stop();
}

function handleKey(key: Key): void {
   if (key.name === 'escape') {
      if (busy && sessionId && client) {
         cancelPendingPermissions();
         client.cancel(sessionId);
      } else if (draft.text !== '') {
         draft.text = '';
         draft.cursor = 0;
      }
      return;
   }
   if (key.name === 'enter' && !key.shift && !key.alt && !key.ctrl) {
      const asking =
         draft.text.trim() === ''
            ? entries.find(entry => entry.kind === 'tool' && entry.status === 'ask')
            : undefined;
      if (asking?.kind === 'tool') {
         answerPermission(asking.callId, 'allow');
         return;
      }
      submit();
      return;
   }
   editDraft(draft, key);
}

surface.focus('dock.editor');
render();
void startAgent();

try {
   for await (const input of session) {
      if (input.type !== 'key') continue;
      if (input.key.ctrl && (input.key.name === 'c' || input.key.name === 'd')) break;
      handleKey(input.key);
      render();
   }
} finally {
   closed = true;
   stopAgent();
   await session.close();
}
