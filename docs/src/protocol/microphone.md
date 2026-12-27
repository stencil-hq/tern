# Microphone Streams

A program on another machine can record speech at the Tern its user
looks through (`tern remote`). The microphone stays there; recognition
stays with your program. omp uses this for push-to-talk. Unlike a
[voice call](live-audio.md), a recording needs neither a speaker nor a
WebRTC peer.

## Feature and permission

List `mic-stream` in your `hello`'s `features`. Only use these messages
when Tern lists it back. It doesn't require `live-audio`.

```text
→ ESC _ tsp;q;{"q":"hello","v":[1],"app":"omp","features":["mic-stream"]} ESC \
← ESC _ tsp;r;{"r":"hello",…,"features":[…, "mic-stream"]} ESC \
← ESC _ tsp;e;{"ev":"audio-endpoints","endpoints":[{"id":"12","label":"can@macbook","mic":true}],"active":"12","remote":true} ESC \
```

The [endpoint list](live-audio.md#endpoints) follows the viewers showing
your pane. Asking for both features gives one list, including older
viewers that can only host a call. `mic:true` means a viewer understands
recording, not that the user has allowed it. `remote:true` means the last
input was from another machine, even if its viewer cannot record. A local
window isn't listed: it shares your machine's devices.

Use only the `active` endpoint with `mic:true`. A [key hold](input.md#holding-a-key)
or a click with action `dictation.toggle` counts as input. Never substitute
a different viewer or the server's microphone for an unavailable remote one.

The user must enable **Remote dictation** on the viewing device in
Settings › Agents › Chat. It is off by default. Turn it on only for trusted
hosts: a program there receives the sound, not just the transcript. Each
open also needs a hold or dictation button press in that pane within the
last 30 seconds. Use a new gesture after a long model download. A tap that
woke your sleeping program counts from the tap, not from when you read it. An
ordinary key, a paste, `hello` or a previous recording grants no access.
The system may ask for microphone access too.

Releasing the key, or a second tap on the button, withdraws access no
`mic-open` has used yet, however long ago the first tap was. Tern can't tell
whether your program acted on the first tap. If it ignored that tap, an open
after the second one is refused, and the tap after that grants access again.

During a recording, releasing the key or tapping the button ends it. Pressing
the key leaves a recording started with the button running until the release.
The release ends it even when you closed or covered the surface, or removed
the field, while the key was down. The `hold` event can't reach that field
any more, so you get the last samples and then `mic-ended`, or a failed
`mic-open` when the microphone hadn't opened yet.

A release or tap stops the microphone at once even while the viewer's
connection stalls. A tap then never starts a recording, not even once the
connection is back.

## Recording

Choose a fresh `stream` token for each utterance. One recording can be
open at a time. A token isn't a [call](live-audio.md#calls) token.

```text
→ {"q":"mic-open","stream":"m1","endpoint":"12","rate":16000}
← {"r":"mic-open","stream":"m1","rate":16000}
← {"ev":"mic-audio","stream":"m1","pcm":"AEAAwA==","level":0.5}
→ {"q":"mic-close","stream":"m1"}
← {"ev":"mic-audio","stream":"m1","pcm":"AAA=","level":0}
← {"r":"mic-close","stream":"m1"}
```

| Message | Meaning |
| --- | --- |
| `mic-open` | Opens the microphone selected in Settings › Agents › Live voice, the system default until chosen. Noise suppression and auto gain follow those settings. There is no speaker to cancel an echo from. `rate` is optional; the only rate is 16000 Hz. The viewer converts the device's rate. |
| `mic-audio` | `pcm` is standard padded base64 of signed 16-bit little-endian mono samples, without a file header. Decode packets in order. `level` is their RMS in `[0, 1]`. |
| `mic-close` | Stops and releases the microphone. Keep reading through its reply: the final samples precede it. A close while opening cancels the recording; a close of an unknown stream also answers plainly. |
| `mic-ended` | The recording stopped on its own. `error` says why. Don't transfer the stream to another endpoint. |

Expect about 20 packets a second, each at most 800 samples (50 ms), with a
shorter last packet. That is 32 kB/s of audio between viewer and daemon,
about 43 kB/s after base64 on the program's input, plus framing. Read that
input continuously, independently of recognition.

## Errors and lifetime

```json
{"r":"mic-open","stream":"m1","error":"no such active microphone endpoint"}
{"ev":"mic-ended","stream":"m2","error":"the microphone viewer is no longer active"}
```

A refused open has `error` instead of `rate`: no permission, a busy or
unavailable microphone, an unsupported rate, or no such active endpoint.
A missing or empty `stream` gets an `error` event rather than a reply.

Close on release, even if the open is unanswered. Losing the endpoint,
hiding its pane, another viewer taking the keys, revoking permission, or
the device failing ends the recording. A pending open fails instead of
sending `mic-ended`. A clean close needs no `mic-ended`. After your
`mic-close`, another viewer taking the keys no longer cuts off the final
samples; a viewer that hides the pane, disconnects or takes over five
seconds still does. Until the reply, a new `mic-open` is refused. Tern
also stops when your program exits, says `hello` again, drops the
feature, returns to the shell or loses its pane.
