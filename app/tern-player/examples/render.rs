//! Renders a recording (`.ompcast`, or asciinema's `.cast`) headlessly to
//! PNGs with the player's own replay and pane glue ([`Player`], driven as a
//! window drives it: app tick, update, fits): one PNG per time, the recording
//! seeked there as the page seeks (the last keyframe at or before it, then
//! every later event up to it).
//!
//! ```text
//! cargo run -p tern-player --example render -- [options] [MS...]
//! ```
//!
//! Without times it renders the start, just after the TSP surface's last
//! frame settled and after the last resize. Options: `--clip FILE` (default
//! `fixtures/tern.ompcast`), `--out DIR` (default
//! `target/tern-player/render`), `--light`, `--width PX` (the canvas's CSS
//! width; its height follows the pane's aspect, 2× device pixels).

use std::{
	path::{Path, PathBuf},
	process::ExitCode,
};

use stencil_cast::{Event, Recording};
use stencil_i18n::tr;
use stencil_ui::{gfx, headless};
use stencil_window::Doc;
use tern_player::{Handle, Player, i18n};

/// The fixture `examples/fixture.rs` writes.
const CLIP: &str = "fixtures/tern.ompcast";
/// Device pixels per CSS px.
const SCALE: f32 = 2.0;
/// Frames run before each shot (16 ms apart): the views fill in, motion
/// settles.
const FRAMES: u32 = 90;

/// Seeks `handle`'s player to `t`: the last keyframe at or before it (a
/// blank header-sized screen before the first), then every later event up
/// to it.
fn seek(handle: &Handle, clip: &Recording, t: u32) -> Result<(), String> {
	let shown: Vec<_> = clip.events().take_while(|&(ms, _)| ms <= t).collect();
	let from = shown
		.iter()
		.rposition(|(_, e)| matches!(e, Event::Keyframe(_)));
	match from.map(|at| &shown[at].1) {
		Some(Event::Keyframe(snapshot)) => handle.keyframe(snapshot).map_err(|e| e.to_string())?,
		_ => handle.clear(clip.size().0, clip.size().1),
	}
	for (ms, event) in &shown[from.map_or(0, |at| at + 1)..] {
		match event {
			Event::Keyframe(_) => {},
			Event::Output(bytes) => handle.feed(bytes, f64::from(*ms)),
			Event::Resize(cols, rows) => handle.resize(*cols, *rows),
		}
	}
	Ok(())
}

/// The default times: the start, after the surface's last frame settled,
/// after the last resize (the end).
fn moments(clip: &Recording) -> Vec<u32> {
	let frame = b"\x1b_tsp;f;";
	let (mut surface, mut resized) = (None, None);
	for (ms, event) in clip.events() {
		match event {
			Event::Output(bytes) if bytes.windows(frame.len()).any(|w| w == frame) => {
				surface = Some(ms);
			},
			Event::Resize(..) => resized = Some(ms),
			_ => {},
		}
	}
	let mut times = vec![0];
	times.extend(surface.map(|ms| ms + 400));
	times.extend(resized.map(|_| clip.duration()));
	times
}

/// Runs `player` as a window would for [`FRAMES`] frames, then renders it
/// to `path`.
fn shoot(
	player: &mut Player,
	(gpu, renderer): &mut (gfx::Gpu, gfx::Renderer),
	path: &Path,
) -> Result<(), String> {
	let mut state = stencil_window::FrameState::default();
	let mut now = 0.0;
	for _ in 0..FRAMES {
		now += 16.0;
		let tick = state.begin(player, now, now);
		state.finish(player, tick);
	}
	// What worker threads produce (highlighting, diagrams) lands first, as
	// the harness's capture waits for it.
	for _ in 0..4 {
		if !headless::settle(headless::Phase::Tick) {
			break;
		}
		state.invalidate();
		let tick = state.begin(player, now, now);
		state.finish(player, tick);
	}
	if headless::settle(headless::Phase::Update) {
		stencil_window::update(player, now);
	}
	while headless::settle(headless::Phase::Updates) {
		stencil_window::update(player, now);
	}
	let clear = Doc::background(player);
	let ui = player.ui();
	ui.scene(gpu, renderer);
	while headless::settle(headless::Phase::Scene) {
		ui.scene(gpu, renderer);
	}
	let (scale, size) = (ui.scale, ui.viewport);
	let px = |v: f32| (v * scale).round() as u32;
	let (scene, glyphs) = ui.frame(gpu, renderer);
	let first =
		renderer.render_to_image(gpu, scene, &mut *glyphs, px(size.w), px(size.h), scale, clear);
	// Glyphs the atlas had no room for draw on a second render.
	let image = if renderer.missing_glyphs() || renderer.settling() {
		renderer.render_to_image(gpu, scene, glyphs, px(size.w), px(size.h), scale, clear)
	} else {
		first
	};
	stencil_image::write_png(path, image.width, image.height, &image.pixels).map_err(|e| {
		tr!("render.path_error", path = path.display().to_string(), error = e.to_string())
	})
}

fn main() -> ExitCode {
	let mut clip_path = None;
	let mut out = PathBuf::from("target/tern-player/render");
	let mut dark = true;
	let mut width = 900.0_f32;
	let mut times = Vec::new();
	let mut args = std::env::args().skip(1);
	while let Some(arg) = args.next() {
		match arg.as_str() {
			"--clip" => clip_path = args.next().map(PathBuf::from).or(clip_path),
			"--out" => out = args.next().map(PathBuf::from).unwrap_or(out),
			"--light" => dark = false,
			"--width" => width = args.next().and_then(|w| w.parse().ok()).unwrap_or(width),
			ms => {
				let Ok(ms) = ms.parse() else {
					eprintln!("{}", tr!("render.unknown_argument", argument = ms));
					return ExitCode::from(2);
				};
				times.push(ms);
			},
		}
	}
	let clip_path = clip_path.unwrap_or_else(|| stencil_checkout::crate_dir!().join(CLIP));
	let clip = match std::fs::read(&clip_path)
		.map_err(|e| e.to_string())
		.and_then(|file| Recording::read(file).map_err(|e| e.to_string()))
	{
		Ok(clip) => clip,
		Err(e) => {
			eprintln!(
				"{}",
				tr!("render.file_error", path = clip_path.display().to_string(), error = e)
			);
			return ExitCode::FAILURE;
		},
	};
	if times.is_empty() {
		times = moments(&clip);
	}
	let gpu = match gfx::Gpu::new() {
		Ok(gpu) => gpu,
		Err(e) => {
			eprintln!("{}", tr!("render.no_gpu", error = e.to_string()));
			return ExitCode::FAILURE;
		},
	};
	let renderer = gfx::Renderer::new(&gpu);
	let mut gfx = (gpu, renderer);
	if let Err(e) = std::fs::create_dir_all(&out) {
		eprintln!(
			"{}",
			tr!("render.file_error", path = out.display().to_string(), error = e.to_string())
		);
		return ExitCode::FAILURE;
	}
	for t in times {
		// A fresh document mints its own glyph and layer keys.
		gfx.1.reset_caches();
		let (cols, rows) = clip.size();
		let (mut player, handle) = Player::new(cols, rows, dark, SCALE);
		if let Err(e) = seek(&handle, &clip, t) {
			eprintln!("{}", tr!("render.time_error", time = t, error = e));
			return ExitCode::FAILURE;
		}
		// The canvas: `width` CSS px at the pane's aspect after the seek,
		// as the page keeps it.
		let mut state = stencil_window::FrameState::default();
		let tick = state.begin(&mut player, 0.0, 0.0);
		state.finish(&mut player, tick);
		let natural = handle.natural();
		let height = (width * natural.h / natural.w).round();
		player.ui().set_viewport(width, height, SCALE);
		let path = out.join(format!("t{t:05}.{}.png", if dark { "dark" } else { "light" }));
		if let Err(e) = shoot(&mut player, &mut gfx, &path) {
			eprintln!("{}", tr!("render.time_error", time = t, error = e));
			return ExitCode::FAILURE;
		}
		println!(
			"{}",
			tr!(
				"render.result",
				path = path.display().to_string(),
				width = width.to_string(),
				height = height.to_string(),
				pane_width = natural.w.to_string(),
				pane_height = natural.h.to_string(),
			)
		);
	}
	ExitCode::SUCCESS
}
