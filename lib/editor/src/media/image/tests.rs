//! The image view mounted headless in a file view: real decoding on the
//! work pool, real layout, synthetic input.

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
	sync::Arc,
	time::{Duration, Instant},
};

use stencil_code::Kind;
use stencil_color::Rgba8;
use stencil_image::encode_png;
use stencil_math::{Size, Vec2};
use stencil_thread::Wake;
use stencil_ui::{
	Document, InputEvent, Modifiers, Pointer, ScrollPhase,
	gfx::{Gpu, Renderer},
};
use stencil_webview::{WebDocument as _, WebEvent};

use super::*;
use crate::{EditorAction, ExternalHandle};

/// A host holding one mounted media view.
struct App {
	/// The document.
	doc:      Document,
	/// The mounted image view handle, when open for images/vectors.
	image:    Option<ImageHandle>,
	/// The mounted external view handle, when open for external files.
	external: Option<ExternalHandle>,
	/// Pixel dimensions and pixels per point put on the clipboard.
	copied:   Rc<RefCell<Option<(u32, u32, f64)>>>,
	/// The vector representation offered beside the bitmap.
	svg:      Rc<RefCell<Option<Vec<u8>>>>,
	/// Selection-changed calls.
	picks:    Rc<Cell<u32>>,
	/// Activate calls.
	active:   Rc<Cell<u32>>,
	/// The host has a larger view for images ([`EditorPolicy::view_image`]).
	larger:   Rc<Cell<bool>>,
	/// Pictures it was asked to show large.
	large:    Rc<Cell<u32>>,
	/// The GPU pictures ([`Document::picture_for`]) draw on, once one is asked
	/// for.
	gpu:      Option<(Gpu, Renderer)>,
}

/// A mounted media block, 800 × 600 at 2× (the view's stage is smaller:
/// the toolbar takes its row).
fn app(kind: Kind) -> App {
	let mut doc = Document::new();
	stencil_kit::add_sheets(&mut doc, stencil_theme_geist::GEIST.tokens);
	stencil_kit::add_sheets(&mut doc, &[stencil_kit::sheets::BASE]);
	stencil_kit::add_sheets(&mut doc, stencil_theme_geist::GEIST.skins);
	stencil_kit::add_sheets(&mut doc, stencil_kit::SHEETS);
	stencil_kit::add_sheets(&mut doc, crate::SHEETS);
	doc.set_viewport(800.0, 600.0, 2.0);
	let doc_body = doc.body();
	// `div.ed > .ed-tools + .ed-body`, as the file view mounts it: the
	// editor's sheet scopes `.ed-body`'s flex box to `.ed`.
	let host = doc.create(stencil_ui::Tag::Div);
	doc.add_class(host, "ed");
	doc.set_style(
		host,
		"position:absolute;left:0;top:0;width:800px;height:600px;display:flex;flex-direction:column",
	);
	doc.append(doc_body, host);
	let tools = doc.create(stencil_ui::Tag::Div);
	doc.add_class(tools, "ed-tools");
	doc.append(host, tools);
	let body = doc.create(stencil_ui::Tag::Div);
	doc.add_class(body, "ed-body");
	doc.append(host, body);

	let copied = Rc::new(RefCell::new(None));
	let svg = Rc::new(RefCell::new(None));
	let picks = Rc::new(Cell::new(0u32));
	let active = Rc::new(Cell::new(0u32));
	let larger = Rc::new(Cell::new(false));
	let large = Rc::new(Cell::new(0u32));

	let copied_c = copied.clone();
	let svg_c = svg.clone();
	let picks_c = picks.clone();
	let active_c = active.clone();
	doc.on_action::<EditorAction>(host, move |_, action| {
		match action {
			EditorAction::CopyImage(data) => {
				*copied_c.borrow_mut() = data
					.image
					.as_ref()
					.map(|image| (image.width, image.height, image.scale));
				*svg_c.borrow_mut() = data
					.custom
					.iter()
					.find(|(t, _)| t == stencil_input::SVG_FLAVOR)
					.map(|(_, bytes)| bytes.clone());
			},
			EditorAction::SelectionChanged => picks_c.set(picks_c.get() + 1),
			EditorAction::Activate => active_c.set(active_c.get() + 1),
			_ => {},
		}
		true
	});

	let larger_c = larger.clone();
	let large_c = large.clone();
	doc.provide(host, EditorPolicy {
		view_image: Some(Rc::new(move |_, _| {
			let on = larger_c.get();
			large_c.set(large_c.get() + u32::from(on));
			on
		})),
		..Default::default()
	});

	let (image, external) = match kind {
		Kind::External => (None, Some(ExternalHandle::mount(&mut doc, body))),
		_ => (Some(ImageHandle::mount(&mut doc, body, tools)), None),
	};

	App { doc, image, external, copied, svg, picks, active, larger, large, gpu: None }
}

impl App {
	/// The image view.
	fn image(&self) -> &ImageView {
		self
			.image
			.expect("mounted")
			.get(&self.doc)
			.expect("image state")
	}

	/// Mutates the mounted image view.
	fn with_image<R>(&mut self, f: impl FnOnce(&mut Document, &mut ImageView) -> R) -> R {
		self
			.image
			.expect("mounted")
			.with(&mut self.doc, f)
			.expect("image state")
	}

	/// Loads `bytes` named `name`.
	fn load(&mut self, bytes: Vec<u8>, name: &str) {
		self.with_image(|doc, v| v.load(doc, Arc::from(bytes), name, &Wake::Noop));
	}

	/// Last copied bitmap `(width, height, scale)`.
	fn copied(&self) -> Option<(u32, u32, f64)> {
		*self.copied.borrow()
	}

	/// Last copied SVG bytes.
	fn svg_bytes(&self) -> Option<Vec<u8>> {
		self.svg.borrow().clone()
	}

	/// Clears the recorded copied bitmap.
	fn clear_copied(&self) {
		*self.copied.borrow_mut() = None;
	}

	/// One frame at `now`: layout, due timers, then the view's tick; painted
	/// on the GPU when a picture waits for a paint (as a window paints).
	fn frame(&mut self, now: f64) -> bool {
		self.doc.update(now);
		self.doc.run_callbacks();
		let more = self
			.image
			.is_some_and(|handle| handle.tick(&mut self.doc, now));
		self.doc.update(now);
		if self.doc.capture_pending() {
			let (gpu, renderer) = self.gpu.get_or_insert_with(|| {
				let gpu = Gpu::new().expect("GPU");
				let renderer = Renderer::new(&gpu);
				(gpu, renderer)
			});
			self.doc.scene(gpu, renderer);
		}
		more
	}

	/// Frames (with real time for the workers) until `done`, from `now`;
	/// returns the time reached.
	fn until(&mut self, mut now: f64, what: &str, mut done: impl FnMut(&mut Self) -> bool) -> f64 {
		let start = Instant::now();
		loop {
			self.frame(now);
			if done(self) {
				return now;
			}
			assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
			std::thread::sleep(Duration::from_millis(1));
			now += 1.0;
		}
	}

	/// Sends `event`.
	fn send(&mut self, event: InputEvent) {
		self.doc.handle_input(event);
	}

	/// The stage's top-left in the viewport.
	fn stage_at(&self) -> Vec2 {
		let stage = self.image().stage;
		let r = self.doc.rect_now(stage).raw();
		r.origin()
	}

	/// Focuses the image.
	fn focus(&mut self) {
		let stage = self.image().stage;
		self.doc.focus(stage);
	}

	/// Presses `key` with `mods` on the focused image.
	fn key(&mut self, key: Key, mods: Modifiers) {
		self.send(InputEvent::KeyDown { key, mods, repeat: false, physical: Default::default() });
		self.send(InputEvent::KeyUp { key, mods, physical: Default::default() });
	}
}

/// A `w × h` PNG whose pixel (x, y) is `(x, y, 7, 200)`.
fn png(w: u32, h: u32) -> Vec<u8> {
	let pixels: Vec<Rgba8> = (0..h)
		.flat_map(|y| (0..w).map(move |x| Rgba8::new(x as u8, y as u8, 7, 200)))
		.collect();
	let mut out = Vec::new();
	encode_png(w, h, &pixels, &mut out).expect("encodes");
	out
}

/// A `frames`-frame looping GIF of `w × h`, frame `i` filled with palette
/// index `i % 4`, each shown `delay_cs` hundredths of a second.
fn gif(w: u16, h: u16, frames: usize, delay_cs: u16) -> Vec<u8> {
	let mut out = Vec::new();
	{
		let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
		let mut enc = gif::Encoder::new(&mut out, w, h, &palette).expect("gif");
		enc.set_repeat(gif::Repeat::Infinite).expect("repeat");
		for i in 0..frames {
			let fill = (i % 4) as u8;
			let frame = gif::Frame {
				width: w,
				height: h,
				delay: delay_cs,
				buffer: std::borrow::Cow::Owned(vec![fill; usize::from(w) * usize::from(h)]),
				..gif::Frame::default()
			};
			enc.write_frame(&frame).expect("frame");
		}
	}
	out
}

const META: Modifiers = Modifiers {
	shift:     false,
	secondary: false,
	alt:       false,
	primary:   true,
	alt_right: false,
};
const SHIFT_META: Modifiers = Modifiers {
	shift:     true,
	secondary: false,
	alt:       false,
	primary:   true,
	alt_right: false,
};
const NONE: Modifiers = Modifiers {
	shift:     false,
	secondary: false,
	alt:       false,
	primary:   false,
	alt_right: false,
};

#[test]
fn a_png_decodes_fits_and_reads_pixels_under_the_pointer() {
	let mut app = app(Kind::Image);
	app.load(png(300, 200), "shot@2x.png");
	let now = app.until(0.0, "the cover", |a| a.image().timings().visible.is_some());
	let facts = app.image().facts();
	assert_eq!((facts.width, facts.height, facts.format), (300, 200, "PNG"));
	assert_eq!(facts.kind(), "PNG · 8-bit RGBA");
	// @2x: 100% is 150 × 100 points, and a small image fits at 100%.
	assert_eq!(app.image().intrinsic(), Some(Size::new(150.0, 100.0)));
	assert!((facts.zoom - 100.0).abs() < 0.01);
	let stage = app.image().stage;
	assert_eq!(
		app.doc
			.attr(stage, "aria-label")
			.and_then(|v| v.text())
			.as_deref(),
		Some("shot@2x.png, 300 by 200")
	);
	// The pointer over image pixel (37, 21) reads its exact straight color.
	let origin = app.stage_at();
	let pose = app.image().camera.as_ref().expect("camera").pose();
	let at = Vec2::new(
		origin.x + pose.origin.x + 37.25 * pose.k,
		origin.y + pose.origin.y + 21.75 * pose.k,
	);
	app.send(InputEvent::PointerMove {
		x:       at.x,
		y:       at.y,
		pointer: Pointer::default(),
		mods:    NONE,
	});
	assert_eq!(app.image().facts().pointer, Some((37, 21, Rgba8::new(37, 21, 7, 200))));
	assert_eq!(app.image().facts().readout().as_deref(), Some("37, 21  #251507C8"));
	assert!(app.picks.get() > 0);
	// ⌘+ steps to 150% about the center; ⌘0 fits again; ⌘C copies.
	app.focus();
	app.key(Key::Char('='), META);
	let now =
		app.until(now, "the zoom flight", |a| !a.image().camera.as_ref().is_some_and(Camera::moving));
	assert!((app.image().facts().zoom - 150.0).abs() < 0.01);
	app.key(Key::Char('0'), META);
	app.until(now, "the fit flight", |a| !a.image().camera.as_ref().is_some_and(Camera::moving));
	assert!(app.image().camera.as_ref().is_some_and(Camera::is_fit));
	app.key(Key::Char('c'), META);
	assert_eq!(app.copied(), Some((300, 200, 2.0)));
	app.key(Key::Char('c'), SHIFT_META);
	assert_eq!(app.doc.copied(), Some("#251507C8"));
}

/// Whether the shown still holds its exact pixels.
fn held(app: &mut App) -> bool {
	matches!(&app.image().content, Content::Raster(p) if p.held())
}

/// Lets one release-check period pass as an idle window does: document
/// time and due timers, no ticks. Returns the time reached.
fn idle(app: &mut App, now: f64) -> f64 {
	let now = now + crate::media::pyramid::EXACT_IDLE_MS;
	app.doc.update(now);
	app.doc.run_callbacks();
	now
}

/// Hides the view as a background tab's pane is (`display: none`, not
/// ticked) until its exact pixels leave, checking they stay through the
/// first check that finds it hidden, then shows it again. Returns the time
/// reached.
fn hidden_until_released(app: &mut App, now: f64) -> f64 {
	let root = app.image().root;
	app.doc.set_style(root, "display:none");
	let now = idle(app, now);
	assert!(held(app), "kept until hidden for the whole delay");
	let now = idle(app, now);
	assert!(!held(app), "released once hidden for the delay");
	app.doc.set_style(root, "");
	now
}

/// Whether the camera has come to rest.
fn landed(app: &mut App) -> bool {
	app.image().camera.as_ref().is_none_or(|c| !c.moving())
}

#[test]
fn large_exact_pixels_leave_once_hidden_and_decode_again_for_zoom_copy_and_readout() {
	use crate::media::pyramid::EXACT_KEEP_BYTES;
	let mut app = app(Kind::Image);
	// At 1× a fitted 1700 × 1300 picture needs level 1, not its pixels.
	app.doc.set_viewport(800.0, 600.0, 1.0);
	let (w, h) = (1700, 1300);
	assert!((w * h * 4) as usize > EXACT_KEEP_BYTES);
	app.load(png(w, h), "poster.png");
	let mut now = app
		.until(0.0, "the pyramid", |a| a.image().timings().pyramid.is_some() && a.image().settled());
	let timings = app.image().timings();
	// Shown, they stay however long nothing happens.
	for _ in 0..3 {
		now = idle(&mut app, now);
	}
	assert!(held(&mut app));
	// Hidden a while they leave; shown again nothing decodes by itself.
	let now = hidden_until_released(&mut app, now);
	app.frame(now + 1.0);
	assert!(!held(&mut app));
	// 100% needs level 0: decoded again, cut, sharp.
	app.focus();
	app.key(Key::Char('f'), NONE);
	let now = app.until(now + 1.0, "level 0 again", |a| a.image().settled() && landed(a));
	assert!((app.image().facts().zoom - 100.0).abs() < 0.01);
	assert!(held(&mut app));
	// A copy decodes them again and goes out when they land.
	app.key(Key::Char('0'), META);
	let now = app.until(now + 1.0, "the fit", landed);
	let now = hidden_until_released(&mut app, now);
	app.frame(now + 1.0);
	app.focus();
	app.key(Key::Char('c'), META);
	assert_eq!(app.copied(), None);
	let now = app.until(now + 1.0, "the deferred copy", |a| a.copied().is_some());
	assert_eq!(app.copied(), Some((w, h, 1.0)));
	assert!(held(&mut app));
	// A readout waits for them, then is exact.
	let now = hidden_until_released(&mut app, now);
	app.frame(now + 1.0);
	let origin = app.stage_at();
	let pose = app.image().camera.as_ref().expect("camera").pose();
	app.send(InputEvent::PointerMove {
		x:       origin.x + pose.origin.x + 400.5 * pose.k,
		y:       origin.y + pose.origin.y + 300.5 * pose.k,
		pointer: Pointer::default(),
		mods:    NONE,
	});
	assert_eq!(app.image().facts().pointer, None);
	app.until(now + 1.0, "the readout", |a| a.image().facts().pointer.is_some());
	assert_eq!(app.image().facts().pointer, Some((400, 300, Rgba8::new(144, 44, 7, 200))));
	// The load's timings stay the load's.
	let after = app.image().timings();
	assert_eq!((after.decode, after.pyramid), (timings.decode, timings.pyramid));
}

#[test]
fn a_double_click_shows_the_picture_large_where_the_host_can_else_zooms_in_place() {
	let mut app = app(Kind::Image);
	app.load(png(1600, 1200), "big.png");
	let now = app.until(0.0, "the cover", |a| a.image().timings().visible.is_some());
	assert!(app.image().camera.as_ref().is_some_and(Camera::is_fit));
	let stage = app.stage_at();
	let dblclick = |app: &mut App| {
		for clicks in 1..=2 {
			let (x, y, pointer, mods) = (stage.x + 100.0, stage.y + 100.0, Pointer::default(), NONE);
			let button = PointerButton::Primary;
			app.send(InputEvent::PointerDown { x, y, button, clicks, pointer, mods });
			app.send(InputEvent::PointerUp { x, y, button, pointer, mods });
		}
	};
	let settled = |a: &mut App| !a.image().camera.as_ref().is_some_and(Camera::moving);
	// The host's larger view takes it: the picture here stays fitted.
	app.larger.set(true);
	dblclick(&mut app);
	assert_eq!(app.large.get(), 1);
	let now = app.until(now, "the view to settle", settled);
	assert!(app.image().camera.as_ref().is_some_and(Camera::is_fit));
	// Without one, it zooms to 100% in place.
	app.larger.set(false);
	dblclick(&mut app);
	app.until(now, "the zoom flight", settled);
	assert!((app.image().facts().zoom - 100.0).abs() < 0.01);
}

#[test]
fn a_mouse_wheel_zooms_about_the_pointer_where_the_host_asks_and_trackpads_still_pan() {
	let mut app = app(Kind::Image);
	app.load(png(1600, 1200), "big.png");
	let now = app.until(0.0, "the cover", |a| a.image().timings().visible.is_some());
	let stage = app.stage_at();
	let local = Vec2::new(300.0, 220.0);
	let wheel = |app: &mut App, dy: f32, precise: bool| {
		app.send(InputEvent::Wheel {
			x: stage.x + local.x,
			y: stage.y + local.y,
			dx: 0.0,
			dy,
			precise,
			phase: ScrollPhase::None,
			momentum: ScrollPhase::None,
			mods: NONE,
		});
	};
	let settled = |a: &mut App| !a.image().camera.as_ref().is_some_and(Camera::moving);
	let cam = |a: &mut App| a.image().camera.clone().expect("camera");
	let fit = app.image().facts().zoom;
	// Not asked (a file view): a notch over the fitted image leaves it.
	wheel(&mut app, -40.0, false);
	let now = app.until(now, "the view to settle", settled);
	assert_eq!(app.image().facts().zoom, fit);
	// Asked: two notches toward the screen zoom in, keeping the image
	// point under the pointer.
	app.with_image(|_, v| v.set_wheel_zoom(true));
	let before = cam(&mut app).to_image(local);
	wheel(&mut app, -40.0, false);
	wheel(&mut app, -40.0, false);
	app.until(now, "the zoom flight", settled);
	let zoomed = app.image().facts().zoom;
	assert!(zoomed > fit * 1.4, "{fit}% → {zoomed}%");
	let after = cam(&mut app).to_image(local);
	assert!((before[0] - after[0]).abs() < 0.5 && (before[1] - after[1]).abs() < 0.5);
	// A trackpad's two-finger scroll pans at the same zoom.
	let top = cam(&mut app).pose().origin[1];
	wheel(&mut app, 30.0, true);
	assert_eq!(app.image().facts().zoom, zoomed);
	assert!(cam(&mut app).pose().origin[1] < top);
}

#[test]
fn a_gif_plays_within_the_ring_and_steps_frames() {
	let mut app = app(Kind::Image);
	app.load(gif(16, 16, 30, 2), "spin@3x.gif");
	let mut now = app.until(0.0, "the first frame", |a| a.image().timings().visible.is_some());
	assert_eq!(app.image().facts().frame, Some((1, 30)));
	// It plays (20 ms a frame) and never holds more than the ring.
	let mut seen = std::collections::BTreeSet::new();
	let start = Instant::now();
	while seen.len() < 30 {
		now = app.until(now, "a frame", |_| true) + 4.0;
		assert!(app.image().resident_frames() <= stencil_code::limits::IMAGE_RING);
		if let Some((i, _)) = app.image().facts().frame {
			seen.insert(i);
		}
		assert!(start.elapsed() < Duration::from_secs(20), "played {seen:?}");
		std::thread::sleep(Duration::from_millis(1));
	}
	// Space pauses; → and ← step, ← across the loop's start too.
	app.focus();
	app.key(Key::Space, NONE);
	app.frame(now);
	let Content::Anim(p) = &app.image().content else {
		panic!("an animation")
	};
	assert!(!p.playing);
	let first = app.image().facts().frame.map(|f| f.0).expect("frame");
	app.key(Key::Right, NONE);
	now = app.until(now, "the next frame", |a| {
		a.image().facts().frame.map(|f| f.0) == Some(first % 30 + 1)
	});
	for _ in 0..=(first % 30) {
		app.key(Key::Left, NONE);
		let want = app
			.image()
			.facts()
			.frame
			.map(|f| if f.0 == 1 { 30 } else { f.0 - 1 });
		now = app.until(now, "the previous frame", |a| a.image().facts().frame.map(|f| f.0) == want);
	}
	assert_eq!(app.image().facts().frame, Some((30, 30)));
	assert!(app.image().resident_frames() <= stencil_code::limits::IMAGE_RING);
	app.key(Key::Char('c'), META);
	assert_eq!(app.copied(), Some((16, 16, 3.0)));
}

#[test]
fn an_svg_renders_and_follows_live_edits_keeping_the_last_good_drawing() {
	let mut app = app(Kind::Vector);
	let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="100" height="50" fill="#ff0000"/></svg>"##;
	app.load(svg.as_bytes().to_vec(), "logo.svg");
	let now = app.until(0.0, "the retained drawing", |a| {
		a.image().timings().visible.is_some() && a.image().settled()
	});
	let facts = app.image().facts();
	assert_eq!((facts.width, facts.height, facts.format), (100, 50, "SVG"));
	assert_eq!(app.image().intrinsic(), Some(Size::new(100.0, 50.0)));
	assert!(app.image().settled());
	let drawing = {
		let scene = app.image().scene.borrow();
		assert!(scene.draws.is_empty());
		scene.svg.as_ref().expect("retained SVG").clone()
	};
	// Hovering draws no picture to read the SVG's pixel while the host shows
	// no readout; Copy color reads it, and bitmap export draws, from the
	// parsed source.
	let origin = app.stage_at();
	let pose = app.image().camera.as_ref().expect("camera").pose();
	app.send(InputEvent::PointerMove {
		x:       origin.x + pose.origin.x + 37.25 * pose.k,
		y:       origin.y + pose.origin.y + 21.75 * pose.k,
		pointer: Pointer::default(),
		mods:    NONE,
	});
	app.frame(now);
	assert!(!app.doc.capture_pending());
	assert_eq!(app.image().facts().pointer, None);
	let media_root = app.image().root;
	copy_color(&mut app.doc, media_root);
	let now = app.until(now, "the copied SVG color", |a| a.doc.copied().is_some());
	assert_eq!(app.doc.copied(), Some("#FF0000FF"));
	assert_eq!(app.image().facts().pointer, Some((37, 21, Rgba8::new(255, 0, 0, 255))));
	copy_image(&mut app.doc, media_root);
	let now = app.until(now, "the copied SVG", |a| a.copied().is_some());
	assert_eq!(app.copied(), Some((200, 100, 1.0)));
	// A zoom changes only the painter's pose: the drawing is ready while
	// the camera moves, with no settle timer or raster upload to wait for.
	// A host showing the readout reads the pixel again once it settles.
	app.with_image(|_, v| v.set_readout(true));
	app.focus();
	app.key(Key::Char('='), META);
	app.frame(now + 1.0);
	assert!(app.image().settled());
	{
		let image = app.image();
		let scene = image.scene.borrow();
		assert!(drawing.ptr_eq(scene.svg.as_ref().expect("retained SVG")));
		assert!(scene.draws.is_empty());
		assert_eq!(scene.pose, image.camera.as_ref().map(Camera::pose));
	}
	let now = app.until(now + 1.0, "the SVG zoom flight", |a| {
		!a.image().camera.as_ref().is_some_and(Camera::moving)
	});
	let now = app.until(now, "the zoomed SVG pixel", |a| a.image().facts().pointer.is_some());
	assert_eq!(
		app.image().facts().pointer.map(|(_, _, color)| color),
		Some(Rgba8::new(255, 0, 0, 255))
	);
	app.clear_copied();
	app.key(Key::Char('c'), META);
	let now = app.until(now, "copy at 150% on a 2× screen", |a| a.copied().is_some());
	assert_eq!(app.copied(), Some((300, 150, 1.0)));
	assert_eq!(app.svg_bytes().as_deref(), Some(svg.as_bytes()));

	let edited =
		svg.replace("width=\"100\" height=\"50\"><rect", "width=\"200\" height=\"100\"><rect");
	app.with_image(|doc, v| v.set_svg_source(doc, &edited, &Wake::Noop));
	// Not before the typing pause.
	app.frame(now + 100.0);
	assert_eq!(app.image().facts().width, 100);
	let now = app.until(now + 160.0, "the replacement drawing", |a| a.image().facts().width == 200);
	let edited_drawing = app
		.image()
		.scene
		.borrow()
		.svg
		.as_ref()
		.expect("edited SVG")
		.clone();
	assert!(!drawing.ptr_eq(&edited_drawing));
	app.with_image(|doc, v| v.set_svg_source(doc, "<svg", &Wake::Noop));
	let err = app.image().err;
	let now = app.until(now + 160.0, "the error chip", |a| a.doc.has_class(err, "on"));
	app.clear_copied();
	app.key(Key::Char('c'), META);
	app.until(now, "copy of the last good drawing", |a| a.copied().is_some());
	assert_eq!(app.svg_bytes().as_deref(), Some(edited.as_bytes()));
	assert_eq!(app.image().facts().width, 200);
	assert!(app.image().failure().is_none());
	assert!(
		edited_drawing.ptr_eq(
			app.image()
				.scene
				.borrow()
				.svg
				.as_ref()
				.expect("last good SVG")
		)
	);
}

#[test]
fn undecodable_bytes_fail_with_the_unsupported_card() {
	let mut app = app(Kind::Image);
	let mut bytes = png(4, 4);
	bytes.truncate(40);
	app.load(bytes, "broken.png");
	app.until(0.0, "the failure", |a| a.image().failure().is_some());
	assert_eq!(app.image().failure().map(|f| f.kind), Some(FailureKind::Unsupported));
}

#[test]
fn an_external_file_loads_scoped_and_falls_back_to_the_card() {
	let mut app = app(Kind::External);
	let ext = app.external.expect("external");
	let page = ext
		.with(&mut app.doc, |doc, v| {
			v.show(doc, Some(std::path::Path::new("/tmp/Q3 report.pdf")), "Q3 report.pdf", "");
			v.page()
		})
		.expect("external");
	assert_eq!(app.doc.web_slot(page).map(|s| s.url.as_str()), Some("file:///tmp/Q3%20report.pdf"));
	// The engine cannot open it (none installed, on Linux): unavailable, the
	// web view gone.
	stencil_webview::deliver(
		&mut app.doc,
		page,
		WebEvent::Failed(String::from("web views are not supported")),
	);
	ext.with(&mut app.doc, |_, v| {
		assert_eq!(v.unavailable(), Some("web views are not supported"));
		assert!(v.take_changed());
	})
	.expect("external");
	assert!(app.doc.web_slot(page).is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn local_readers_can_open_files_with_a_browser_proxy() {
	use stencil_webview::{WebProxy, WebProxyProtocol};

	let mut app = app(Kind::External);
	let proxy = WebProxy {
		realm:    None,
		protocol: WebProxyProtocol::Http,
		host:     "proxy.lan".into(),
		port:     7890,
		user:     String::new(),
		password: String::new(),
	};
	app.doc.set_web_default_proxy(Some(&proxy));
	let ext = app.external.unwrap();
	for file in ["/tmp/doc.pdf", "/tmp/video.mp4", "/tmp/audio.mp3"] {
		let page = ext
			.with(&mut app.doc, |doc, v| {
				v.show(doc, Some(std::path::Path::new(file)), file, "");
				v.page()
			})
			.unwrap();
		let slot = app.doc.web_slot(page).unwrap();
		assert_eq!(slot.url, format!("file://{file}"));
		assert_eq!(app.doc.web_proxy(page), slot.needs.supports_proxy().then_some(&proxy));
	}
}

#[test]
fn a_click_into_the_external_page_activates_the_block() {
	let mut app = app(Kind::External);
	let page = app
		.external
		.expect("external")
		.with(&mut app.doc, |doc, v| {
			v.show(doc, Some(std::path::Path::new("/tmp/clip.mp4")), "clip.mp4", "");
			v.page()
		})
		.expect("external");
	// The native view keeps the press from the document: its focus is all
	// the block hears.
	let focus = |app: &mut App, on| {
		stencil_webview::deliver(&mut app.doc, page, WebEvent::Focus(on));
	};
	focus(&mut app, false);
	assert_eq!(app.active.get(), 0);
	focus(&mut app, true);
	assert_eq!(app.active.get(), 1);
}

#[test]
fn density_follows_the_name_then_png_phys() {
	let info = |format, density| Info {
		format,
		width: 10,
		height: 10,
		depth: 8,
		color: stencil_image::ColorType::Rgba,
		density,
		frames: 1,
		duration_ms: 0,
		plays: 1,
		icc: None,
		orientation: stencil_image::Orientation::Normal,
		pages: 1,
		exif: Vec::new(),
	};
	assert_eq!(density("icon@2x.png", &info(Format::Png, None)), 2.0);
	assert_eq!(density("icon@3x.png", &info(Format::Png, Some(72.0))), 3.0);
	assert_eq!(density("shot.png", &info(Format::Png, Some(144.0))), 2.0);
	assert_eq!(density("shot.png", &info(Format::Png, Some(143.99))), 2.0);
	// 96 dpi is not a multiple of 72; a JPEG's 300 dpi is print metadata.
	assert_eq!(density("shot.png", &info(Format::Png, Some(96.0))), 1.0);
	assert_eq!(density("photo.jpg", &info(Format::Jpeg, Some(144.0))), 1.0);
	assert_eq!(density("mail@home.png", &info(Format::Png, None)), 1.0);
}

#[test]
fn extension_only_tga_and_svgz_load_in_image_view() {
	// 2×1 uncompressed 24-bit top-down TGA without a TGA 2.0 footer: no magic
	// number, resolved by its extension.
	let tga = vec![0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 24, 0x20, 0, 0, 255, 255, 0, 0];
	assert_eq!(Format::sniff(&tga), None);
	let mut tga_app = app(Kind::Image);
	tga_app.load(tga, "albedo.tga");
	tga_app
		.until(0.0, "TGA decoded", |a| a.image().timings().visible.is_some() && a.image().settled());
	let facts = tga_app.image().facts();
	assert_eq!((facts.format, facts.width, facts.height), ("TGA", 2, 1));
	assert!(tga_app.image().failure().is_none());

	// Gzip-compressed `<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="red"/></svg>`.
	const SVGZ: &[u8] = &[
		31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 109, 204, 75, 14, 128, 32, 12, 0, 209, 171, 52, 61, 128,
		37, 234, 194, 24, 224, 50, 130, 148, 4, 63, 129, 198, 122, 124, 117, 239, 122, 94, 198, 182,
		43, 193, 189, 149, 189, 57, 100, 145, 115, 38, 82, 213, 78, 135, 238, 168, 137, 122, 99, 12,
		189, 2, 65, 115, 16, 118, 56, 33, 112, 204, 137, 197, 225, 136, 222, 214, 184, 200, 111, 130,
		53, 151, 226, 176, 198, 128, 228, 237, 183, 240, 15, 197, 234, 160, 153, 106, 0, 0, 0,
	];
	let mut svgz_app = app(Kind::Image);
	svgz_app.load(SVGZ.to_vec(), "mark.svgz");
	let now = svgz_app.until(0.0, "SVGZ rendered", |a| {
		a.image().timings().visible.is_some() && a.image().settled()
	});
	let facts = svgz_app.image().facts();
	assert_eq!((facts.format, facts.width, facts.height), ("SVG", 8, 4));
	assert!(svgz_app.image().failure().is_none());
	svgz_app.focus();
	svgz_app.key(Key::Char('c'), META);
	svgz_app.until(now, "the copied SVGZ", |a| a.copied().is_some());
	assert_eq!(svgz_app.copied(), Some((16, 8, 1.0)));
	assert_eq!(svgz_app.svg_bytes().as_deref(), Some(br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="red"/></svg>"#.as_slice()));
}

/// `STENCIL_IMAGE_PERF=/path/to/24mp.jpg cango test -p stencil-editor
/// --release -- --ignored --nocapture perf`: thumbnail, preview, decode,
/// pyramid and first visible times of a real JPEG (several, `:`-separated),
/// and the UI time per shown frame of a 500-frame GIF.
#[test]
#[ignore = "perf measurement, run in release with STENCIL_IMAGE_PERF"]
fn perf() {
	for path in std::env::var("STENCIL_IMAGE_PERF")
		.iter()
		.flat_map(|p| p.split(':'))
	{
		let bytes = std::fs::read(path).expect("the JPEG");
		let mut app = app(Kind::Image);
		let clock = Instant::now();
		let ms = |c: Instant| c.elapsed().as_secs_f64() * 1000.0;
		app.load(bytes, "photo.jpg");
		loop {
			let now = ms(clock);
			app.frame(now);
			let t = app.image().timings();
			if t.pyramid.is_some() && t.visible.is_some() && t.sharp.is_some() {
				break;
			}
			std::thread::sleep(Duration::from_micros(500));
		}
		let t = app.image().timings();
		let facts = app.image().facts();
		let at = |v: Option<f64>| v.map_or_else(|| "-".to_owned(), |v| format!("{v:.1} ms"));
		println!(
			"{path} {}×{}: EXIF thumbnail on screen {}, fitted preview on screen {} (reduced decode \
			 {}), needed level everywhere {}, full decode {} (worker), pyramid {}, GPU {} MB",
			facts.width,
			facts.height,
			at(t.placeholder),
			at(t.visible),
			at(t.preview),
			at(t.sharp),
			at(t.decode),
			at(t.pyramid),
			app.image().gpu_bytes() >> 20
		);
		// Pan/zoom frames at 100%: the UI cost of one camera frame.
		app.key(Key::Char('f'), NONE);
		let mut worst = 0.0f64;
		let mut total = 0.0;
		for i in 0..240 {
			let now = ms(clock);
			app.send(InputEvent::Wheel {
				x:        400.0,
				y:        300.0,
				dx:       if i % 2 == 0 { 30.0 } else { -30.0 },
				dy:       12.0,
				precise:  true,
				phase:    ScrollPhase::Changed,
				momentum: ScrollPhase::None,
				mods:     NONE,
			});
			let at = Instant::now();
			app.frame(now);
			let t = ms(at);
			worst = worst.max(t);
			total += t;
			std::thread::sleep(Duration::from_micros(2000));
		}
		println!("pan at 100%: tick+layout {:.3} ms mean, {worst:.3} ms worst", total / 240.0);
	}
	let mut app = app(Kind::Image);
	app.load(gif(480, 270, 500, 2), "long.gif");
	let mut now = app.until(0.0, "the first frame", |a| a.image().timings().visible.is_some());
	let (mut shown, mut worst, mut total, mut max_ring) = (0, 0.0f64, 0.0, 0);
	let mut last = app.image().facts().frame;
	while shown < 300 {
		now += 5.0;
		let at = Instant::now();
		app.image.expect("image").tick(&mut app.doc, now);
		let t = at.elapsed().as_secs_f64() * 1000.0;
		let frame = app.image().facts().frame;
		if frame != last {
			shown += 1;
			worst = worst.max(t);
			total += t;
			last = frame;
		}
		max_ring = max_ring.max(app.image().resident_frames());
		std::thread::sleep(Duration::from_millis(1));
	}
	println!(
		"GIF 480×270 × 500: UI per shown frame {:.3} ms mean, {worst:.3} ms worst; at most \
		 {max_ring} frames resident",
		total / f64::from(shown)
	);
	assert!(max_ring <= stencil_code::limits::IMAGE_RING);
}

#[test]
fn multipage_tiff_navigates_pages_in_image_view() {
	// Minimal 3-page uncompressed RGB little-endian TIFF with distinct sizes.
	let make_multipage = |specs: &[(u16, u16, [u8; 3])]| {
		let mut out = b"II*\0\x08\0\0\0".to_vec();
		let mut next_patch: Option<usize> = None;
		for &(w, h, rgb) in specs {
			let ifd_start = out.len() as u32;
			if let Some(p) = next_patch {
				out[p..p + 4].copy_from_slice(&ifd_start.to_le_bytes());
			}
			let pixels: Vec<u8> = std::iter::repeat_n(rgb, usize::from(w) * usize::from(h))
				.flatten()
				.collect();
			// 8 entries: Width, Height, Bits(3 shorts), Compression, Photometric,
			// StripOffsets, SamplesPerPixel, StripByteCounts.
			let ifd_len = 2 + 8 * 12 + 4;
			let bits_off = ifd_start + ifd_len as u32;
			let strip_off = bits_off + 6;
			out.extend_from_slice(&8u16.to_le_bytes());
			let mut entry = |tag: u16, kind: u16, count: u32, val: u32| {
				out.extend_from_slice(&tag.to_le_bytes());
				out.extend_from_slice(&kind.to_le_bytes());
				out.extend_from_slice(&count.to_le_bytes());
				out.extend_from_slice(&val.to_le_bytes());
			};
			entry(256, 3, 1, u32::from(w));
			entry(257, 3, 1, u32::from(h));
			entry(258, 3, 3, bits_off);
			entry(259, 3, 1, 1);
			entry(262, 3, 1, 2);
			entry(273, 4, 1, strip_off);
			entry(277, 3, 1, 3);
			entry(279, 4, 1, pixels.len() as u32);
			next_patch = Some(out.len());
			out.extend_from_slice(&0u32.to_le_bytes());
			for b in [8u16, 8, 8] {
				out.extend_from_slice(&b.to_le_bytes());
			}
			out.extend_from_slice(&pixels);
		}
		out
	};

	let tiff = make_multipage(&[(4, 2, [255, 0, 0]), (2, 4, [0, 255, 0]), (3, 3, [0, 0, 255])]);
	let mut app = app(Kind::Image);
	app.load(tiff, "scans.tiff");
	let now = app.until(0.0, "page 0", |a| a.image().settled());
	let f0 = app.image().facts();
	assert_eq!((f0.width, f0.height, f0.page), (4, 2, Some((1, 3))));
	let nav = app.image().page_nav;
	assert!(app.doc.has_class(nav, "on"));

	// Advance to page 2 (0-based 1) via `]`.
	app.focus();
	app.key(Key::Char(']'), NONE);
	let now = app.until(now, "page 1", |a| a.image().settled() && a.image().facts().width == 2);
	let f1 = app.image().facts();
	assert_eq!((f1.width, f1.height, f1.page), (2, 4, Some((2, 3))));

	// Advance to page 3 (0-based 2) via `]`, then back via `[`.
	app.key(Key::Char(']'), NONE);
	let now = app.until(now, "page 2", |a| a.image().settled() && a.image().facts().width == 3);
	let f2 = app.image().facts();
	assert_eq!((f2.width, f2.height, f2.page), (3, 3, Some((3, 3))));

	app.key(Key::Char('['), NONE);
	let _ =
		app.until(now, "back to page 1", |a| a.image().settled() && a.image().facts().width == 2);
	assert_eq!(app.image().facts().page, Some((2, 3)));
}
