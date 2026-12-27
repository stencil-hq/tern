# Stencil on HarmonyOS

This phone sample opens a Stencil document with a text field and a Clear
button. An ArkTS ability supplies the window, display settings and keyboard
insets. Rust handles layout, touch and text editing, and presents frames
through Vulkan on the XComponent surface.

The sample uses the bundle ID `org.stencil.ohos.example`. It runs offline
and keeps copied text in memory within the app. It includes no Tern client,
pairing flow, signing identity or distribution configuration.

## Build on macOS

Install the repository's [build tools](../../README.md#building-from-source),
`jq` and DevEco Studio with the HarmonyOS 26.0.1 SDK and Native SDK. The
[build profile](project/build-profile.json5) targets 26.0.1 and accepts
26.0.0 or later. If DevEco Studio is outside `/Applications`, set
`DEVECO_HOME` to the app's `Contents` directory.

Run from the repository root with the pinned Rust toolchain.

```sh
rustup target add aarch64-unknown-linux-ohos
just check-stencil-ohos
just stencil-ohos
```

The first recipe checks the Rust code. The second builds an unsigned debug
HAP, verifies the ARM64 libraries and checks that the C bridge imports the
entry points Rust exports. Neither step requires a phone or a developer
account. The output is `target/harmonyos/stencil-ohos-unsigned.hap`.

## Run on a phone

Each build prints a fresh DevEco project directory under `target/harmonyos/`.
Open that directory in DevEco Studio, select the connected ARM64 phone,
configure local debug signing for the sample and run the entry module.
Keep signing files in the generated directory or outside the checkout.
Rebuild with `just stencil-ohos` after changing Rust code.

1. Open **Stencil**. Check that the text field and **Clear** fit inside
   the system bars.
2. Tap the field. Type `nihao` with a Chinese input method and select
   `你好`. The candidate should appear once. Insert a newline, press
   Backspace and check that both characters remain.
3. Rotate the phone with the keyboard open. Press Back to hide it, return
   to the home screen and reopen the sample. The text should remain while
   the process is alive, and the field should still accept input.
4. Tap **Clear** and verify the field empties. Switch system appearance
   and check that the text stays legible in both themes.

## Test on the host

After fetching the [test assets](../../README.md#building-from-source),
run the input, geometry and document tests with cargo-nextest.

```sh
cargo nextest run --locked -p stencil-platform -p stencil-ohos -E 'test(ohos_) | package(stencil-ohos)'
```

Host tests exercise the editor and document without an ArkTS ability.
Use a phone to verify native keyboard callbacks, surface recreation and
Vulkan presentation.
