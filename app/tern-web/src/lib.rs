//! Tern's web client as a WebAssembly module: the terminal on a `<canvas>`,
//! rendered with the browser's WebGPU, attached to the session daemon that
//! `tern web serve` fronts (see `tern::web`). The module is Tern's
//! web entry (`#[app]`'s `mount`, see `stencil_window::web`): the identity
//! and extensions of the native app, booted by `tern::web::boot`
//! from the daemon's address.
//!
//! ```js
//! import init, { mount, mountSurface, takeSurface } from "./pkg/stencil_tern_web.js";
//!
//! await init();
//! const tern = await mount(document.querySelector("canvas"), ["ws://127.0.0.1:8377/wire?token=…"]);
//! // …later
//! tern.unmount();
//! ```
//!
//! The same module can host a page-driven TSP program without a daemon:
//!
//! ```js
//! const surface = await mountSurface(document.querySelector("canvas"), {
//!   theme: "system",
//!   onEvent: json => console.log(JSON.parse(json)),
//! });
//! surface.feedRaw(new TextEncoder().encode("Hello from the page\r\n"));
//! // …later
//! surface.unmount();
//! ```
//!
//! ### Standalone fallback fonts
//!
//! `mountSurface(canvas, { fontBaseUrl: "/fonts/" })` loads standalone Noto
//! fallback faces from your mirror instead of `raw.githubusercontent.com`.
//! Use an HTTP(S) URL or a path relative to the document's base URL. A
//! trailing slash is optional; credentials, queries and fragments are not
//! allowed. Mirror the catalog from Tern's `src/web/fonts/public.rs` at the
//! matching release: keep each repository, commit and file path under your
//! base. For example, `https://raw.githubusercontent.com/notofonts/noto-cjk/…`
//! becomes `/fonts/notofonts/noto-cjk/…`. Serve the exact pinned files without
//! redirects, allow the origin in `connect-src`, and enable CORS if the
//! mirror is cross-origin. Without `fontBaseUrl` the standalone loader uses
//! GitHub Raw.
//!
//! The standalone loader chooses faces locally and downloads them on demand.
//! It verifies the SHA-256 pin before using cached or fetched bytes. Requests
//! omit credentials and referrers; the mirror sees the requested face, not
//! the individual characters.
//!
//! A valid `fontUrl` option takes precedence and uses a trusted Tern daemon
//! instead. Its `/fonts?chars=…` lookup sends missing Unicode codepoints in
//! the query, even if your own session transport is end-to-end encrypted.
//! Omit `fontUrl` to keep that lookup on the client.
//!
//! With the string-argument entry, pass `["--surface"]` to `mount` and
//! retrieve the page's bridge with `takeSurface()` after the mount resolves.
//!
//! CSS sizes the canvas; Tern follows its size and the device pixel ratio.
//! `just tern-web` builds the module and its page (`index.html`) into
//! `target/tern-web`, which `tern web serve` serves. Empty on native targets.
#![cfg(wasm)]

pub use tern::{
	view::app::mount,
	web::embed::{TernSurface, mount_surface, take_surface},
};
