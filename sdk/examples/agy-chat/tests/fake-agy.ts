#!/usr/bin/env bun
/** A fake `agy acp` for tests: streams a reply and asks for approval when asked. */
import { createInterface } from 'node:readline';

const sessionId = 'session-test';

interface PermissionWait {
   readonly promptId: number;
   readonly toolCallId: string;
}

interface ReadWait {
   readonly promptId: number;
}

const permissions = new Map<number, PermissionWait>();
const answers = new Map<string, string>();
let nextRequestId = 100;
let singleApproval: { readonly promptId: number; readonly requestId: number } | null = null;
let twoApprovals: { readonly promptId: number; remaining: number } | null = null;
let readWait: (ReadWait & { readonly requestId: number }) | null = null;
let authenticated = false;

function send(message: unknown): void {
   process.stdout.write(`${JSON.stringify(message)}\n`);
}

function notify(update: unknown): void {
   send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId, update } });
}

function reply(id: unknown, result: unknown): void {
   send({ jsonrpc: '2.0', id, result });
}

function finish(promptId: number, text: string): void {
   notify({
      sessionUpdate: 'agent_message_chunk',
      content: { type: 'text', text },
   });
   reply(promptId, { stopReason: 'end_turn' });
}

function askPermission(promptId: number, toolCallId: string, title: string): number {
   const requestId = nextRequestId++;
   notify({
      sessionUpdate: 'tool_call',
      toolCallId,
      title,
      kind: 'edit',
      status: 'in_progress',
   });
   permissions.set(requestId, { promptId, toolCallId });
   send({
      jsonrpc: '2.0',
      id: requestId,
      method: 'session/request_permission',
      params: {
         sessionId,
         toolCall: { toolCallId, title, kind: 'edit', status: 'pending' },
         options: [
            { optionId: 'once', name: 'Allow once', kind: 'allow_once' },
            { optionId: 'always', name: 'Always allow', kind: 'allow_always' },
            { optionId: 'reject', name: 'Reject', kind: 'reject_once' },
         ],
      },
   });
   return requestId;
}

function handlePrompt(id: number, text: string): void {
   if (text === 'approve') {
      const requestId = askPermission(id, 'tool-1', 'Edit file');
      singleApproval = { promptId: id, requestId };
      return;
   }
   if (text === 'two') {
      twoApprovals = { promptId: id, remaining: 2 };
      askPermission(id, 'tool-a', 'First edit');
      askPermission(id, 'tool-b', 'Second edit');
      return;
   }
   if (text.startsWith('read:')) {
      const requestId = nextRequestId++;
      readWait = { promptId: id, requestId };
      send({
         jsonrpc: '2.0',
         id: requestId,
         method: 'fs/read_text_file',
         params: { path: text.slice('read:'.length).trim() },
      });
      return;
   }
   finish(id, `echo: ${text}`);
}

function permissionAnswer(result: unknown): string {
   const outcome = (result as { outcome?: { outcome?: string; optionId?: string } } | undefined)
      ?.outcome;
   if (outcome?.outcome === 'selected' && typeof outcome.optionId === 'string') {
      return outcome.optionId;
   }
   return 'cancelled';
}

function handleResponse(id: number, result: unknown): void {
   if (readWait && readWait.requestId === id) {
      const content = (result as { content?: string } | undefined)?.content ?? '';
      finish(readWait.promptId, `read: ${content.trim()}`);
      readWait = null;
      return;
   }
   const permission = permissions.get(id);
   if (permission) {
      permissions.delete(id);
      if (singleApproval && singleApproval.requestId === id) {
         notify({
            sessionUpdate: 'tool_call_update',
            toolCallId: permission.toolCallId,
            status: 'completed',
         });
         finish(singleApproval.promptId, `**Applied** the edit (${permissionAnswer(result)}).`);
         singleApproval = null;
         return;
      }
      if (twoApprovals) {
         answers.set(permission.toolCallId, permissionAnswer(result));
         twoApprovals.remaining--;
         if (twoApprovals.remaining === 0) {
            finish(
               twoApprovals.promptId,
               `tool-a=${answers.get('tool-a')} tool-b=${answers.get('tool-b')}`
            );
            twoApprovals = null;
         }
      }
   }
}

function handleRequest(id: number | string, method: string, params: Record<string, unknown>): void {
   switch (method) {
      case 'initialize':
         reply(id, {
            protocolVersion: 1,
            authMethods: [{ id: 'test-login', name: 'Test login' }],
         });
         break;
      case 'authenticate':
         authenticated = true;
         reply(id, {});
         break;
      case 'session/new':
         reply(id, { sessionId });
         break;
      case 'session/prompt':
         if (!authenticated) {
            send({ jsonrpc: '2.0', id, error: { code: -32000, message: 'not signed in' } });
            break;
         }
         handlePrompt(
            Number(id),
            ((params['prompt'] ?? []) as Array<{ text?: string }>)
               .map(block => block.text ?? '')
               .join(' ')
               .trim()
         );
         break;
      default:
         send({ jsonrpc: '2.0', id, error: { code: -32601, message: `Unknown ${method}` } });
   }
}

const lines = createInterface({ input: process.stdin });
lines.on('line', line => {
   let message: {
      id?: number | string;
      method?: string;
      params?: Record<string, unknown>;
      result?: unknown;
   };
   try {
      message = JSON.parse(line) as typeof message;
   } catch {
      return;
   }
   if (message.method !== undefined) {
      handleRequest(message.id ?? 0, message.method, message.params ?? {});
      return;
   }
   if (typeof message.id === 'number') handleResponse(message.id, message.result);
});
