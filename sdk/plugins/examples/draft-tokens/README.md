# Draft Tokens

A window-only plugin that marks the slash commands and skills in a
`tern acp` chat's draft while you type it, so you can see where each one
ends. Commands (`/review`) and skills (`$refactor`, `/skill:tests`) have
different tints.

```sh
tern plugin install github.com/stencil-hq/tern/sdk/plugins/examples/draft-tokens
```

The plugin subscribes to `draft_changed`, which carries the whole draft each
time it changes, finds the tokens (`tokens.luau`) and marks their bytes with
`cx.session:annotate`. The marks are drawn under the composer's text: the
caret, selecting, copying, `@` completion and what is sent stay as they are.

It reads the draft alone and works with every ACP agent. It doesn't ask the
agent which commands exist, so a name the agent doesn't know is marked too.
Left unmarked:

- prices (`$20`), variables in capitals (`$HOME`) and assignments (`$x=1`)
- paths (`/usr/bin`, `/notes.txt`) and top-level directories (`/tmp`)
- inline code and fenced code
- drafts over 32 KiB
- omp, which draws its own chips

To change the tints, edit `tone` and `muted` in `window.luau`.
Full API: <https://docs.stencil.so/tern/reference/events.html#draft_changed>.
