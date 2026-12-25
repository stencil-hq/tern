# agy-chat

A small Antigravity chat drawn with Tern's TypeScript SDK. It spawns
`agy acp --process-per-session`, speaks the Agent Client Protocol over stdio,
and renders the session as Tern's native chat: streamed Markdown replies,
tool call cards and the `tool` approval panel.

This is a focused SDK example, not a replacement for Tern's built-in
Antigravity integration. A fuller OMP-style frontend (pickers, sessions,
YOLO mode, an ACP proxy and a Luau launcher) lives at
[LinhDangDev/agy-omp](https://github.com/LinhDangDev/agy-omp).

## What it shows

- `src/acp.ts` spawns `agy acp`, initializes and authenticates, opens a
  session, streams `session/update` notifications, answers concurrent
  `session/request_permission` requests, and reads files for the agent when
  asked.
- `src/index.ts` draws the transcript, composer and tool cards with
  `@stencil-hq/tern` (`connect`, `node`, `md`, `editor`, `tool`), handling
  keys and approval actions through SDK handlers.
- `tests/` runs the client against a fake ACP agent, including two concurrent
  permission requests answered out of order.

## Prerequisites

- [Bun](https://bun.sh/) on `PATH`
- Google Antigravity CLI (`agy`) on `PATH`, already signed in
- [Tern](https://stencil.so/tern)

## Run

From this directory, inside a Tern pane:

```sh
cd sdk/examples/agy-chat
bun install
bun run src/index.tsx
```

Options:

| Option | Effect |
| --- | --- |
| `--agy-bin PATH` | The agent executable to run (default `agy`) |
| `--cwd DIR` | Working directory for the session (default the current directory) |
| `-h`, `--help` | Show usage |

Enter sends the draft, Escape cancels the active turn (or clears the draft),
and Ctrl+C quits. When the agent asks for permission, Tern draws the approval
panel on the tool card: click the agent's Allow, always-allow or Reject
button, or press Enter with an empty draft for a one-time allow. Escape
cancels the turn and denies any pending request.

The agent runs with the permissions you grant it in this folder. Keep the
draft and the working directory free of secrets you would not share with the
agent.

## Develop

```sh
bun run typecheck
bun test
```
