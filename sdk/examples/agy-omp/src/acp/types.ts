/** JSON-RPC request/response identifier (number or string). */
export type JsonRpcId = number | string;

/** JSON-RPC 2.0 request envelope sent to or received from an ACP peer. */
export interface JsonRpcRequest {
   jsonrpc: '2.0';
   id: JsonRpcId;
   method: string;
   params?: unknown;
}

/** JSON-RPC 2.0 notification envelope with no response id. */
export interface JsonRpcNotification {
   jsonrpc: '2.0';
   method: string;
   params?: unknown;
}

/** JSON-RPC 2.0 response envelope for a request id. */
export interface JsonRpcResponse {
   jsonrpc: '2.0';
   id: JsonRpcId;
   result?: unknown;
   error?: { code: number; message: string; data?: unknown };
}

/** Agent or client name/version reported by ACP `initialize`. */
export interface AcpImplementation {
   name: string;
   title?: string | null;
   version?: string;
}

/** Result of ACP `initialize`, including advertised capabilities and auth methods. */
export interface AcpInitializeResult {
   protocolVersion: number;
   agentInfo?: AcpImplementation | null;
   agentCapabilities?: {
      loadSession?: boolean;
      promptCapabilities?: {
         image?: boolean;
         audio?: boolean;
         embeddedContext?: boolean;
      };
      sessionCapabilities?: {
         list?: Record<string, unknown> | null;
         resume?: Record<string, unknown> | null;
         load?: Record<string, unknown> | null;
         close?: Record<string, unknown> | null;
         delete?: Record<string, unknown> | null;
         fork?: Record<string, unknown> | null;
         additionalDirectories?: Record<string, unknown> | null;
      } | null;
      auth?: {
         logout?: Record<string, unknown> | null;
      } | null;
   };
   authMethods?: Array<{
      id: string;
      name: string;
      type?: string;
      description?: string | null;
      args?: string[];
   }>;
}

/** One selectable ACP session execution mode. */
export interface AcpSessionMode {
   id: string;
   name: string;
   description?: string | null;
}

/** Current session mode plus all advertised modes. */
export interface AcpSessionModeState {
   currentModeId: string;
   availableModes: AcpSessionMode[];
}

/** Legacy ACP model entry (pre-configOptions agents). */
export interface AcpLegacyModel {
   modelId: string;
   name: string;
   description?: string | null;
}

/** Legacy model selector state returned by older ACP agents. */
export interface AcpLegacyModelState {
   currentModelId: string;
   availableModels: AcpLegacyModel[];
}

/** One option inside an ACP select config option. */
export interface AcpConfigSelectOption {
   value: string;
   name: string;
   description?: string | null;
}

/** Grouped select options shown under a category header. */
export interface AcpConfigSelectGroup {
   group: string;
   name: string;
   options: AcpConfigSelectOption[];
}

/** ACP session configuration option (mode, model, thought level, boolean flag). */
export interface AcpConfigOption {
   id: string;
   name: string;
   description?: string | null;
   category?: 'mode' | 'model' | 'model_config' | 'thought_level' | string | null;
   type: 'select' | 'boolean';
   currentValue: string | boolean;
   options?: Array<AcpConfigSelectOption | AcpConfigSelectGroup>;
}

/** Result of `session/new`, `session/load`, `session/resume`, or `session/fork`. */
export interface AcpNewSessionResult {
   sessionId: string;
   modes?: AcpSessionModeState | null;
   models?: AcpLegacyModelState | null;
   configOptions?: AcpConfigOption[] | null;
}

/** Metadata for one session returned by `session/list`. */
export interface AcpSessionInfo {
   sessionId: string;
   cwd: string;
   title?: string | null;
   updatedAt?: string | null;
}

/** Result of ACP `session/list`. */
export interface AcpListSessionsResult {
   sessions: AcpSessionInfo[];
   nextCursor?: string | null;
}

/** Content block used in prompts, messages, and resource links. */
export interface AcpContentBlock {
   type: 'text' | 'image' | 'audio' | 'resource_link' | 'resource';
   text?: string;
   uri?: string;
   name?: string;
   mimeType?: string;
   data?: string;
   resource?: { uri: string; text?: string; mimeType?: string };
}

/** Diff preview attached to an agent tool call. */
export interface AcpToolCallDiff {
   type: 'diff';
   path: string;
   oldText?: string | null;
   newText: string;
}

/** Text content block attached to an agent tool call. */
export interface AcpToolCallTextContent {
   type: 'content';
   content: AcpContentBlock;
}

/** Terminal reference attached to an agent tool call. */
export interface AcpToolCallTerminal {
   type: 'terminal';
   terminalId: string;
}

/** Union of tool-call content previews (diff, text, or terminal). */
export type AcpToolCallContent = AcpToolCallDiff | AcpToolCallTextContent | AcpToolCallTerminal;

/** File location mentioned by a tool call. */
export interface AcpToolCallLocation {
   path: string;
   line?: number | null;
}

/** High-level tool category reported by the agent. */
export type AcpToolKind =
   | 'read'
   | 'edit'
   | 'delete'
   | 'move'
   | 'search'
   | 'execute'
   | 'think'
   | 'fetch'
   | 'switch_mode'
   | 'other';

/** Lifecycle status of an agent tool call. */
export type AcpToolStatus = 'pending' | 'in_progress' | 'completed' | 'failed';

/** Tool call payload shared by `tool_call` and `tool_call_update` updates. */
export interface AcpToolCallData {
   toolCallId: string;
   title?: string | null;
   name?: string | null;
   kind?: AcpToolKind | null;
   status?: AcpToolStatus | null;
   content?: AcpToolCallContent[] | null;
   locations?: AcpToolCallLocation[] | null;
   rawInput?: unknown;
   rawOutput?: unknown;
}

/** One step in an agent plan update. */
export interface AcpPlanEntry {
   content: string;
   priority: 'high' | 'medium' | 'low';
   status: 'pending' | 'in_progress' | 'completed';
}

/** Slash command advertised by the agent for the composer. */
export interface AcpAvailableCommand {
   name: string;
   description: string;
   input?: { hint: string } | null;
}

/** Token usage update for the current session. */
export interface AcpUsageUpdate {
   used: number;
   size: number;
   cost?: { amount: number; currency: string } | null;
}

/** Discriminated union of `session/update` notifications emitted by the agent. */
export type AcpSessionUpdate =
   | { sessionUpdate: 'user_message_chunk'; content: AcpContentBlock; messageId?: string | null }
   | { sessionUpdate: 'agent_message_chunk'; content: AcpContentBlock; messageId?: string | null }
   | { sessionUpdate: 'agent_thought_chunk'; content: AcpContentBlock; messageId?: string | null }
   | ({ sessionUpdate: 'tool_call' } & AcpToolCallData)
   | ({ sessionUpdate: 'tool_call_update' } & AcpToolCallData)
   | { sessionUpdate: 'plan'; entries: AcpPlanEntry[] }
   | { sessionUpdate: 'available_commands_update'; availableCommands: AcpAvailableCommand[] }
   | { sessionUpdate: 'current_mode_update'; currentModeId: string }
   | { sessionUpdate: 'config_option_update'; configOptions: AcpConfigOption[] }
   | { sessionUpdate: 'session_info_update'; title?: string | null; updatedAt?: string | null }
   | ({ sessionUpdate: 'usage_update' } & AcpUsageUpdate)
   | { sessionUpdate: 'notice'; severity: string; title: string; description?: string | null }
   | {
        sessionUpdate: 'compaction_update';
        compactionId: string;
        status: string;
        error?: string | null;
     }
   | { sessionUpdate: 'compaction_summary_chunk'; compactionId: string; content: AcpContentBlock };

/** One option in a `session/request_permission` prompt. */
export interface AcpPermissionOption {
   optionId: string;
   name: string;
   kind: 'allow_once' | 'allow_always' | 'reject_once' | 'reject_always';
}

/** Parameters of `session/request_permission` from the agent. */
export interface AcpRequestPermissionParams {
   sessionId: string;
   toolCall: AcpToolCallData;
   options: AcpPermissionOption[];
}

/** Stop reason returned by `session/prompt`. */
export interface AcpPromptResult {
   stopReason: 'end_turn' | 'max_tokens' | 'max_turn_requests' | 'refusal' | 'cancelled';
}

/** Flattens grouped ACP select options into a single list. */
export function flattenConfigOptions(
   options?: Array<AcpConfigSelectOption | AcpConfigSelectGroup>
): Array<AcpConfigSelectOption & { group?: string }> {
   if (!options) return [];
   const flat: Array<AcpConfigSelectOption & { group?: string }> = [];
   for (const entry of options) {
      if ('options' in entry && Array.isArray(entry.options)) {
         for (const opt of entry.options) {
            flat.push({ ...opt, group: entry.name });
         }
      } else if ('value' in entry) {
         flat.push(entry);
      }
   }
   return flat;
}

/**
 * Single public auto-approval selector for permission prompts.
 * Prefers `allow_once` so disabling YOLO later does not leave permanent allowlist entries.
 */
export function selectAutoApproveOption(
   options: AcpPermissionOption[]
): AcpPermissionOption | undefined {
   return (
      options.find(o => o.kind === 'allow_once') ??
      options.find(o => o.kind === 'allow_always') ??
      options.find(o => o.kind !== 'reject_once' && o.kind !== 'reject_always')
   );
}
