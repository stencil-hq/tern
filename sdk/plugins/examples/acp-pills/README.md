# ACP Pills

An optional Window plugin that highlights slash commands and skill references
as you type in the focused ACP composer. The pills leave the draft unchanged.
They don't run commands or check whether the provider supports them.

From the root of a Tern checkout, link the example locally:

```sh
tern plugin link sdk/plugins/examples/acp-pills
```

Try these checks offline in an already open ACP chat. Leave the draft unsent.

1. Type `/help café 東京 $tidy` into an empty composer. The pills should cover
   only `/help` and `$tidy`, even after the multibyte UTF-8 text.
2. Add words before `$tidy` until the draft wraps. The pill should follow the
   token. Click inside it to place the caret, then drag across it to select text.
3. Switch to another pane. The pills should disappear and return when you
   refocus the composer. Clear the draft and check that no pills remain.

4. Enter `~~~`, `/hide`, `~~~~`, and `/review` on separate lines. Only
   `/review` should have a pill: the longer closing fence ends the code block.

To remove the example:

```sh
tern plugin unlink acp-pills
```
