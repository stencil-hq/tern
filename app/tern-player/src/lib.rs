//! Tern's pane renderer as a small WebAssembly module: it plays `.ompcast`
//! version 2 recordings (a Tern pane's exact output, VT and TSP) on a
//! `<canvas>` with the browser's WebGPU. The live clip viewer serves it at
//! `/player/` (`just tern-player` builds it into target/tern-player/pkg).
//!
//! It draws what a Tern pane draws, without Tern: a mirror
//! `stencil_term::Terminal` with TSP surfaces modeled, the
//! `stencil_termview::Grid` with Tern's grid options, and the surfaces'
//! `tern_surface::View`s in the grid's block, dock, layer and cover hosts
//! ([`Player`], its glue a compact port of Tern's per-frame pane code). The
//! page owns timing (play, pause, seek, speed) and feeds the events; the
//! player draws on its own frame loop whenever fed. The recorded
//! `cols`×`rows` grid is never refitted to the canvas: the whole pane scales
//! to fill it, rendered at the device pixel ratio.
//!
//! ```js
//! import init, { mount } from "/player/tern_player.js";
//!
//! await init({ module_or_path: "/player/tern_player_bg.wasm" });
//! const player = await mount(canvas, header.cols, header.rows, dark);
//! player.keyframe(snapshot, ms);           // `k`: Screen::save() bytes
//! player.feed(new TextEncoder().encode(text), ms); // `o` (and `x` bytes)
//! player.resize(cols, rows);               // `r`
//! player.feed(new Uint8Array(), position); // after a seek: where it landed;
//!                                          // and as a quiet stretch plays
//! canvas.style.aspectRatio = `${player.width()} / ${player.height()}`;
//! // …later
//! player.free();
//! ```
//!
//! On native targets the replay core builds too: `examples/render.rs`
//! renders a recording at chosen times to PNGs with the same [`Player`].

/// Messages used by the player and its recording tools.
pub mod i18n;
mod pane;
mod player;
#[cfg(wasm)]
mod web;

pub use player::{Handle, Player};
