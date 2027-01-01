//! [`ModelStage`]: an element drawing a 3D model the user moves around.
//!
//! Controls (EXAMINE: every model but a VRML scene asking otherwise): drag
//! orbits and flings on release; ⇧-drag or a middle-button drag pans; pinch
//! zooms, as does the wheel per [`Wheel`]; a double-click (or a two-finger
//! double tap) flies home. With focus: arrows orbit, ⇧ + arrows pan,
//! `+`/`−` zoom, `0` or Home flies home. The view glides to where input puts
//! the camera, and a flight home takes longer the farther it goes
//! ([`Orbit`]).
//!
//! A live VRML scene ([`ModelStage::show_world`]) runs on the stage: it
//! advances every frame on VRML time (ISO/IEC 14772-1 4.11), its bound
//! viewpoint is home and carries the view when it jumps or moves (6.53), and
//! its `NavigationInfo` (6.29) chooses how the user moves ([`Navigate`]):
//! - WALK and FLY look around first person: drag turns the view (the scene
//!   follows the pointer), ⇧-drag or a middle-button drag travels (up goes
//!   forward, sideways steps sideways), the wheel and pinch travel forward and
//!   back. With focus: ↑/↓ or W/S travel, ←/→ turn, A/D or ⇧ + ←/→ step
//!   sideways, ⇧ + ↑/↓ rise and sink (FLY) or look up and down (WALK), `+`/`−`
//!   step. Travel goes at the scene's speed and collides with it (6.8); walking
//!   keeps the avatar its height above the ground, climbs steps and falls.
//! - NONE: no navigation at all; the scene's sensors and anchors still work.
//! - `N` cycles through the modes the scene allows ([`ModelStage::modes`]).
//!
//! In every mode the pointer over a pointing-device sensor or an `Anchor`
//! (4.6.7) turns to a hand, an anchor's description its title, and a press
//! there drags the sensor rather than the camera; PageUp/PageDown bind the
//! previous/next described viewpoint; Home, `0` and a double-click return to
//! the bound viewpoint.
//!
//! The stage's state (camera, model, scene, base color) lives in a shared
//! cell its painter and handlers capture, so a DOM rebuilt under it (a
//! streamed markdown reply) mounts the same stage on its new element and the
//! camera stays where the user left it.

use std::{borrow::Cow, cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc};

use stencil_color::Rgba;
use stencil_gfx::Radii;
use stencil_i18n::tr;
use stencil_kit::motion::fling::VelocityTracker;
use stencil_math::{Mat4, Quat, Vec2, Vec3};
use stencil_mesh::{
	Bounds, Navigation, Orbit, Viewpoint,
	orbit::{Depth, Matrices},
	vrml::{self, Action, BoundView, Pointer, Viewer, World},
};
use stencil_ui::{
	Document, Event, EventKind, Key, KeyPress, NodeId, PaintCx, Painted, PointerButton, ScrollPhase,
	VarColor, css::Property,
};

use crate::{
	Built, Textures, build,
	model::{Model, ModelState, ModelVertex, ModelView},
	render::ModelNode,
	walk::{Gait, Held, Rover},
};

/// Base color when the page sets no `--m3d-base`: a light clay gray.
const BASE: Rgba = Rgba::new(0.74, 0.75, 0.78, 1.0);

/// Width of point-cloud splats, CSS px.
const POINT_SIZE: f32 = 2.0;

/// How fast the turntable ([`ModelStage::set_spin`]) turns the model, as
/// a drag to the right would (CSS px per second): about a turn in 16 s.
const SPIN_PX_PER_S: f32 = 48.0;

/// Longest step the turntable takes between two frames (s): a stalled
/// frame doesn't jump the model ahead.
const SPIN_MAX_STEP: f32 = 0.1;

/// Zoom per CSS px of mouse wheel (a 100 px notch zooms ×1.22).
const WHEEL_ZOOM: f32 = 0.002;

/// Zoom per CSS px of a ⌘/Ctrl trackpad scroll.
const PRECISE_ZOOM: f32 = 0.01;

/// Pixels of drag one arrow key stands for.
const ARROW_PX: f32 = 40.0;

/// Share of the view one ⇧ + arrow pans.
const ARROW_PAN: f32 = 0.1;

/// Zoom of one `+` / `−`.
const KEY_ZOOM: f32 = 1.25;

/// Seconds of travel at the scene's speed per CSS px of a travel drag (a
/// 100 px drag travels one second's worth).
const DRAG_SECONDS: f32 = 0.01;

/// Seconds of travel per CSS px of wheel.
const WHEEL_SECONDS: f32 = 0.005;

/// Seconds of travel per unit of a pinch's log scale.
const PINCH_SECONDS: f32 = 2.0;

/// Seconds of travel of one `+` / `−`.
const KEY_SECONDS: f32 = 0.5;

/// VRML time at document time 0 while the clock is pinned
/// ([`stencil_time::clock::pinned`]: headless runs and tests):
/// 2026-01-01T00:00:00Z, so they see the same time every run.
const EPOCH: f64 = 1_767_225_600.0;

/// Anchor activations kept for the owner to collect ([`ModelStage::actions`]);
/// older ones are dropped.
const ACTIONS_KEPT: usize = 8;

/// How a stage answers wheel events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
	/// Two-finger scroll orbits the model; a mouse wheel, or ⌘/Ctrl + scroll,
	/// zooms (the file viewer, where the model is the whole view).
	Capture,
	/// The wheel scrolls the page; only ⌘/Ctrl + wheel zooms (inline figures).
	Pass,
}

/// How the user moves through a scene: VRML `NavigationInfo` types
/// (ISO/IEC 14772-1 6.29).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Navigate {
	/// Orbit, pan and zoom around the model.
	Examine,
	/// First person on foot: level travel, gravity, terrain following.
	Walk,
	/// First person flying: travel along the view, no gravity.
	Fly,
	/// No navigation: only the scene's sensors and anchors move the view.
	None,
}

impl Navigate {
	/// Every mode, in the order controls list them.
	pub const ALL: [Self; 4] = [Self::Examine, Self::Walk, Self::Fly, Self::None];

	/// Its localized name in controls.
	pub fn label(self) -> Cow<'static, str> {
		tr!(match self {
			Self::Examine => "navigation.examine",
			Self::Walk => "navigation.walk",
			Self::Fly => "navigation.fly",
			Self::None => "navigation.none",
		})
	}

	/// The mode a `NavigationInfo.type` string names (case-sensitive).
	fn parse(name: &str) -> Option<Self> {
		match name {
			"EXAMINE" => Some(Self::Examine),
			"WALK" => Some(Self::Walk),
			"FLY" => Some(Self::Fly),
			"NONE" => Some(Self::None),
			_ => None,
		}
	}

	/// How the first-person camera travels in this mode.
	const fn gait(self) -> Option<Gait> {
		match self {
			Self::Walk => Some(Gait::Walk),
			Self::Fly => Some(Gait::Fly),
			Self::Examine | Self::None => None,
		}
	}
}

/// The modes `types` (a `NavigationInfo.type` list) allows, in
/// [`Navigate::ALL`] order, and the one to start in: the first recognised
/// type, else EXAMINE. With `ANY` listed, or nothing recognised (the spec's
/// default `ANY`), EXAMINE, WALK and FLY (and NONE when listed) are allowed.
fn modes(types: &[String]) -> (Vec<Navigate>, Navigate) {
	let named: Vec<Navigate> = types.iter().filter_map(|t| Navigate::parse(t)).collect();
	let any = named.is_empty() || types.iter().any(|t| t == "ANY");
	let first = named.first().copied().unwrap_or(Navigate::Examine);
	let allowed = Navigate::ALL
		.into_iter()
		.filter(|m| named.contains(m) || (any && *m != Navigate::None))
		.collect();
	(allowed, first)
}

/// What a drag in progress moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grip {
	/// The orbit turns.
	Orbit,
	/// The orbit pans.
	Pan,
	/// The first-person view turns.
	Look,
	/// The first-person view travels.
	Travel,
	/// A pointing-device sensor of the scene (4.6.7).
	Sensor,
}

/// A drag in progress.
#[derive(Clone, Copy, Debug)]
struct Drag {
	/// The pointer at the last move, viewport CSS px.
	last: Vec2,
	/// What it moves.
	grip: Grip,
}

/// What a wheel gesture over the stage does, decided by its first step and
/// kept to its last, momentum included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Claim {
	/// It zooms; its momentum is swallowed (the zoom stops with the fingers).
	Zoom,
	/// It orbits, momentum and all.
	Orbit,
}

/// First-person travel keys held, one bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Keys(u8);

impl Keys {
	const BACK: u8 = 1 << 1;
	const DOWN: u8 = 1 << 7;
	const FORWARD: u8 = 1;
	const LEFT: u8 = 1 << 4;
	const RIGHT: u8 = 1 << 5;
	const TURN_LEFT: u8 = 1 << 2;
	const TURN_RIGHT: u8 = 1 << 3;
	const UP: u8 = 1 << 6;

	/// The bits `key` holds, ⇧ held per `shift` when pressed; every bit it
	/// may hold when released (`shift` None).
	fn of(key: Key, shift: Option<bool>) -> u8 {
		let either = |plain: u8, shifted: u8| match shift {
			Some(false) => plain,
			Some(true) => shifted,
			None => plain | shifted,
		};
		match key {
			Key::Up => either(Self::FORWARD, Self::UP),
			Key::Down => either(Self::BACK, Self::DOWN),
			Key::Left => either(Self::TURN_LEFT, Self::LEFT),
			Key::Right => either(Self::TURN_RIGHT, Self::RIGHT),
			Key::Char('w' | 'W') => Self::FORWARD,
			Key::Char('s' | 'S') => Self::BACK,
			Key::Char('a' | 'A') => Self::LEFT,
			Key::Char('d' | 'D') => Self::RIGHT,
			_ => 0,
		}
	}

	/// The motion these keys hold.
	fn held(self) -> Held {
		let axis = |plus: u8, minus: u8| {
			f32::from(u8::from(self.0 & plus != 0)) - f32::from(u8::from(self.0 & minus != 0))
		};
		Held {
			ahead: axis(Self::FORWARD, Self::BACK),
			side:  axis(Self::RIGHT, Self::LEFT),
			rise:  axis(Self::UP, Self::DOWN),
			turn:  axis(Self::TURN_LEFT, Self::TURN_RIGHT),
		}
	}
}

/// A live VRML scene on the stage.
struct Scene {
	/// The world.
	world:      World,
	/// The images its maps and panoramas show, for rebuilds.
	textures:   Textures,
	/// The world's mesh generation the model was built from.
	generation: u64,
	/// The pose version last drawn.
	pose:       Option<u64>,
	/// Vertex edits in force, by first vertex.
	patched:    BTreeMap<u32, Vec<ModelVertex>>,
	/// The bound viewpoint node and values last followed.
	bound:      Option<vrml::NodeId>,
	/// The bound viewpoint's values last followed.
	viewpoint:  Option<Viewpoint>,
	/// The bound navigation now.
	navigation: Navigation,
	/// The modes it allows.
	modes:      Vec<Navigate>,
	/// The pointer is over sensor geometry, and the anchor description
	/// there.
	hover:      (bool, Option<String>),
}

/// What the painter and handlers share.
struct State {
	/// The element drawing the stage.
	node:     Option<NodeId>,
	/// How the wheel acts.
	wheel:    Wheel,
	/// The examining camera.
	orbit:    Orbit,
	/// The first-person camera.
	rover:    Rover,
	/// How the user moves now.
	mode:     Navigate,
	/// The model shown.
	built:    Option<Built>,
	/// What the model is drawn under now.
	look:     Arc<ModelState>,
	/// Numbers the states a scene's poses give.
	version:  u64,
	/// The bounds and author's viewpoint the camera last framed.
	framed:   Option<(Bounds, Option<Viewpoint>)>,
	/// The live VRML scene.
	scene:    Option<Scene>,
	/// The drag in progress.
	drag:     Option<Drag>,
	/// The drag's pointer samples, for a fling.
	velocity: VelocityTracker,
	/// What the wheel gesture under way does, when the stage took it.
	claim:    Option<Claim>,
	/// First-person travel keys held.
	keys:     Keys,
	/// The viewport's aspect at the last paint.
	aspect:   f32,
	/// Model → clip space at the last paint (pointer rays).
	clip:     Mat4,
	/// VRML time at document time 0, seconds since the epoch; set at the
	/// first time asked for.
	epoch:    Option<f64>,
	/// Anchor activations not collected yet.
	actions:  Vec<Action>,
	/// `--m3d-base` as last read.
	base:     VarColor,
	/// What paints draw the model with: gfx keeps its render while the
	/// view and look hold.
	render:   Arc<ModelNode>,
	/// The turntable turns the model ([`ModelStage::set_spin`]): the
	/// document time (ms) it last turned it, `None` before its first frame.
	#[expect(
		clippy::option_option,
		reason = "outer: whether the turntable runs; inner: the time it last turned, None before \
		          its first frame"
	)]
	spin:     Option<Option<f64>>,
}

impl State {
	/// The camera's eye and rotation (−Z ahead, +Y up) now.
	fn view(&self) -> (Vec3, Quat) {
		match self.mode.gait() {
			Some(_) => self.rover.view(),
			None => self.orbit.eye(self.aspect),
		}
	}

	/// The clip planes the scene asks for (6.29): the near plane at half
	/// the avatar's collision distance, the far one at the visibility limit.
	fn depth(&self) -> Depth {
		let Some(scene) = &self.scene else {
			return Depth::default();
		};
		let nav = &scene.navigation;
		Depth {
			near: (nav.avatar[0] > 0.0).then_some(nav.avatar[0] * 0.5),
			far:  (nav.visibility_limit > 0.0).then_some(nav.visibility_limit),
		}
	}

	/// This frame's matrices for a viewport of `aspect`.
	fn matrices(&self, aspect: f32) -> Matrices {
		match self.mode.gait() {
			Some(_) => {
				let bounds = self.framed.as_ref().map(|(b, _)| *b);
				let center = bounds.map_or(Vec3::ZERO, |b| b.center());
				let radius = bounds.map_or(1.0, |b| b.radius());
				self.rover.matrices(aspect, self.depth(), center, radius)
			},
			None => self.orbit.matrices(aspect),
		}
	}

	/// VRML time (ISO/IEC 14772-1 4.11) at document time `now` ms: the wall
	/// clock ([`stencil_time::clock::now`]), or the fixed [`EPOCH`] plus
	/// document time while the clock is pinned (headless).
	fn time(&mut self, now: f64) -> f64 {
		let epoch = *self.epoch.get_or_insert_with(|| {
			if stencil_time::clock::pinned().is_some() {
				EPOCH
			} else {
				stencil_time::clock::now().as_duration().as_secs_f64() - now / 1000.0
			}
		});
		epoch + now / 1000.0
	}

	/// Frames `bounds` from `viewpoint` (VRML: the bound one): new bounds or
	/// a new viewpoint move the camera's home; it goes there unless the
	/// user moved it.
	fn frame(&mut self, bounds: Bounds, viewpoint: Option<Viewpoint>) {
		if self
			.framed
			.as_ref()
			.is_some_and(|(b, v)| *b == bounds && *v == viewpoint)
		{
			return;
		}
		self.orbit.frame(bounds, viewpoint.as_ref());
		self.rover.set_reach(4.0 * bounds.radius());
		if let Some(v) = &viewpoint {
			if self.rover.touched() {
				self.rover.rehome(v);
			} else {
				self.rover.jump(v);
			}
		}
		self.framed = Some((bounds, viewpoint));
	}

	/// Switches to `mode`, the other camera taking over the view where it
	/// is.
	fn switch(&mut self, mode: Navigate) {
		if mode == self.mode {
			return;
		}
		// The camera changes between orbiting and first person.
		// An untouched view stays home exactly.
		if mode.gait().is_some() != self.mode.gait().is_some() {
			let (eye, rotation) = self.view();
			let touched = match self.mode.gait() {
				Some(_) => self.rover.touched(),
				None => self.orbit.touched(),
			};
			match (mode.gait(), touched) {
				(Some(_), true) => self.rover.place(eye, rotation),
				(Some(_), false) => self.rover.home(0.0, true),
				(None, true) => self.orbit.place(eye, rotation, self.aspect),
				(None, false) => self.orbit.home(0.0, true),
			}
		}
		self.orbit.stop();
		self.rover.stop();
		self.keys = Keys::default();
		self.mode = mode;
	}

	/// Flies home, whichever camera is on.
	fn home(&mut self, now: f64) {
		match self.mode.gait() {
			Some(_) => self.rover.home(now, false),
			None => self.orbit.home(now, false),
		}
	}

	/// Collects the scene's queued actions, keeping the last few.
	fn collect(&mut self) {
		let Some(scene) = &mut self.scene else {
			return;
		};
		self.actions.extend(scene.world.actions());
		let excess = self.actions.len().saturating_sub(ACTIONS_KEPT);
		self.actions.drain(..excess);
	}
}

/// An element drawing a 3D model with orbit controls, or a live VRML scene
/// with its own navigation (see the module docs); base color from the
/// element's `--m3d-base`. Cloning shares the stage.
#[derive(Clone)]
pub struct ModelStage {
	/// The shared state.
	state: Rc<RefCell<State>>,
}

impl ModelStage {
	/// A stage showing nothing, mounted nowhere yet.
	pub fn new(wheel: Wheel) -> Self {
		Self {
			state: Rc::new(RefCell::new(State {
				node: None,
				wheel,
				orbit: Orbit::new(),
				rover: Rover::new(),
				mode: Navigate::Examine,
				built: None,
				look: Arc::default(),
				version: 0,
				framed: None,
				scene: None,
				drag: None,
				velocity: VelocityTracker::default(),
				claim: None,
				keys: Keys::default(),
				aspect: 1.0,
				clip: Mat4::IDENTITY,
				epoch: None,
				actions: Vec::new(),
				base: VarColor::default(),
				render: ModelNode::new(),
				spin: None,
			})),
		}
	}

	/// Makes `node` draw this stage and take its input: class `m3d-stage`,
	/// focusable, with its painter and handlers. Mounting on a new element
	/// (a rebuilt DOM) moves the stage there, camera and all.
	pub fn mount(&self, doc: &mut Document, node: NodeId) {
		let dragging = {
			let mut st = self.state.borrow_mut();
			st.node = Some(node);
			st.drag.is_some()
		};
		doc.add_class(node, "m3d-stage");
		doc.set_attr(node, "tabindex", "0");
		if dragging {
			// The element under a drag was rebuilt: the new one holds the
			// pointer until the release.
			doc.set_pointer_capture(node);
			doc.add_class(node, "dragging");
		}
		doc.set_painted(node, StagePaint(Rc::clone(&self.state)));
		let on = |doc: &mut Document, kind, f: fn(&mut Document, &RefCell<State>, &mut Event)| {
			let state = Rc::clone(&self.state);
			doc.on_event(node, kind, move |doc: &mut Document, ev: &mut Event| f(doc, &state, ev));
		};
		on(doc, EventKind::PointerDown, down);
		on(doc, EventKind::PointerMove, moved);
		on(doc, EventKind::PointerUp, up);
		on(doc, EventKind::PointerCancel, lost);
		on(doc, EventKind::LostPointerCapture, lost);
		on(doc, EventKind::PointerLeave, left);
		on(doc, EventKind::DblClick, home);
		on(doc, EventKind::SmartMagnify, home);
		on(doc, EventKind::Wheel, wheel);
		on(doc, EventKind::Magnify, magnify);
		on(doc, EventKind::KeyDown, key);
		on(doc, EventKind::KeyUp, key_up);
		on(doc, EventKind::Blur, blur);
	}

	/// Shows `built` (`None`: nothing) under its own state, seen from
	/// `viewpoint` when the file names one (a glTF camera, a VRML
	/// `Viewpoint`), else framed by its bounds; a live scene shown before
	/// stops. New bounds or a new viewpoint move the camera's home; the
	/// camera goes there unless the user moved it, so a model growing while
	/// it streams stays framed.
	pub fn show(&self, doc: &mut Document, built: Option<Built>, viewpoint: Option<Viewpoint>) {
		let mut st = self.state.borrow_mut();
		st.scene = None;
		st.switch(Navigate::Examine);
		st.orbit.set_depth(Depth::default());
		if let Some(built) = &built {
			st.frame(bounds(&built.model), viewpoint);
		}
		st.look = built.as_ref().map_or_default(|b| Arc::clone(&b.state));
		st.built = built;
		release(doc, &st);
		repaint(doc, &st);
	}

	/// Runs the VRML scene `world` on the stage, drawn as `built` (what
	/// [`build`] made of `world.mesh()` and `textures`, which the stage
	/// keeps to build again when the scene's geometry changes shape). The
	/// camera starts at the bound viewpoint (unless the user moved it on a
	/// scene shown before) and navigates as its `NavigationInfo` says,
	/// keeping the mode the user chose when the scene still allows it.
	pub fn show_world(&self, doc: &mut Document, world: World, textures: Textures, built: Built) {
		let mut st = self.state.borrow_mut();
		let navigation = world.mesh().navigation.clone().unwrap_or_default();
		let (allowed, first) = modes(&navigation.types);
		let kept = st.scene.is_some() && allowed.contains(&st.mode);
		let viewpoint = world.mesh().viewpoint.clone();
		let bound = world.stacks().viewpoint.last().copied();
		let generation = world.generation();
		st.scene = Some(Scene {
			world,
			textures,
			generation,
			pose: None,
			patched: BTreeMap::new(),
			bound,
			viewpoint: viewpoint.clone(),
			navigation,
			modes: allowed,
			hover: (false, None),
		});
		let depth = st.depth();
		st.orbit.set_depth(depth);
		st.frame(bounds(&built.model), viewpoint);
		if !kept {
			st.switch(first);
		}
		st.look = Arc::clone(&built.state);
		st.built = Some(built);
		release(doc, &st);
		repaint(doc, &st);
	}

	/// Runs `f` on the live scene's world (to attach an inlined scene,
	/// say); None without one. A mesh `f` derived again is built at once;
	/// the rest shows from the next frame.
	pub fn world<R>(&self, doc: &mut Document, f: impl FnOnce(&mut World) -> R) -> Option<R> {
		let mut st = self.state.borrow_mut();
		let scene = st.scene.as_mut()?;
		let out = f(&mut scene.world);
		if scene.world.generation() != scene.generation {
			rebuild(&mut st);
		}
		repaint(doc, &st);
		Some(out)
	}

	/// Replaces the images the live scene's maps and panoramas show and
	/// builds its model again with them.
	pub fn set_textures(&self, doc: &mut Document, textures: Textures) {
		let mut st = self.state.borrow_mut();
		let Some(scene) = &mut st.scene else {
			return;
		};
		scene.textures = textures;
		rebuild(&mut st);
		repaint(doc, &st);
	}

	/// The `Anchor` activations the owner must act on (opening another
	/// file), oldest first, collected once; only the last few are kept.
	pub fn actions(&self) -> Vec<Action> {
		let mut st = self.state.borrow_mut();
		st.collect();
		std::mem::take(&mut st.actions)
	}

	/// The live scene's viewpoints a list shows: (index in
	/// `world.mesh().viewpoints`, description), those without a
	/// description left out (6.53).
	pub fn viewpoints(&self) -> Vec<(usize, String)> {
		let st = self.state.borrow();
		st.scene
			.as_ref()
			.map_or_default(|scene| described(&scene.world))
	}

	/// The index (in `world.mesh().viewpoints`) of the viewpoint bound now;
	/// None without one or a live scene.
	pub fn bound_viewpoint(&self) -> Option<usize> {
		self.state.borrow().scene.as_ref()?.world.bound_viewpoint()
	}

	/// Binds viewpoint `index` of `world.mesh().viewpoints` as the user's
	/// choice (`set_bind TRUE`): its `jump` decides whether the view goes
	/// there.
	pub fn bind_viewpoint(&self, doc: &mut Document, index: usize) {
		let mut st = self.state.borrow_mut();
		let time = st.time(doc.now);
		if let Some(scene) = &mut st.scene {
			scene.world.bind_viewpoint(time, index);
		}
		repaint(doc, &st);
	}

	/// The navigation modes the user may switch between (one: nothing to
	/// choose).
	pub fn modes(&self) -> Vec<Navigate> {
		let st = self.state.borrow();
		st.scene
			.as_ref()
			.map_or_else(|| vec![Navigate::Examine], |s| s.modes.clone())
	}

	/// The navigation mode now.
	pub fn mode(&self) -> Navigate {
		self.state.borrow().mode
	}

	/// Switches to navigation mode `mode` when the scene allows it, the
	/// view staying where it is.
	pub fn set_mode(&self, doc: &mut Document, mode: Navigate) {
		let mut st = self.state.borrow_mut();
		if st.scene.as_ref().is_some_and(|s| s.modes.contains(&mode)) {
			st.switch(mode);
			release(doc, &st);
			repaint(doc, &st);
		}
	}

	/// How many of the scene's lights do not shine (past the GPU's cap).
	pub fn lights_dropped(&self) -> usize {
		self
			.state
			.borrow()
			.built
			.as_ref()
			.map_or_default(|b| b.dropped)
	}

	/// Flies the camera home; the turntable stops.
	pub fn reset(&self, doc: &mut Document) {
		let mut st = self.state.borrow_mut();
		st.spin = None;
		st.home(doc.now);
		repaint(doc, &st);
	}

	/// Makes orbiting drags rubber-band at the poles, springing back on
	/// release (a touch screen's orbit, [`Orbit::set_elastic`]); off at
	/// first.
	pub fn set_elastic(&self, on: bool) {
		self.state.borrow_mut().orbit.set_elastic(on);
	}

	/// Starts (`on`) or stops the turntable: the examined model turns about
	/// its upright axis on its own, a turn in about 16 s, pausing while a
	/// drag holds it. First-person navigation (a VRML scene walking or
	/// flying) doesn't turn.
	pub fn set_spin(&self, doc: &mut Document, on: bool) {
		let mut st = self.state.borrow_mut();
		if st.spin.is_some() == on {
			return;
		}
		st.spin = on.then_some(None);
		repaint(doc, &st);
	}

	/// Whether the turntable turns the model ([`Self::set_spin`]).
	pub fn spinning(&self) -> bool {
		self.state.borrow().spin.is_some()
	}

	/// The element drawing the stage, once mounted.
	pub(crate) fn node(&self) -> Option<NodeId> {
		self.state.borrow().node
	}

	/// Whether the user moved the camera since it was last home.
	pub fn touched(&self) -> bool {
		let st = self.state.borrow();
		match st.mode.gait() {
			Some(_) => st.rover.touched(),
			None => st.orbit.touched(),
		}
	}

	/// Whether a model is shown.
	pub fn has_model(&self) -> bool {
		self.state.borrow().built.is_some()
	}

	/// The model shown, if any.
	pub fn model(&self) -> Option<Arc<Model>> {
		self
			.state
			.borrow()
			.built
			.as_ref()
			.map(|b| Arc::clone(&b.model))
	}

	/// The state the model is drawn under now.
	pub fn look(&self) -> Arc<ModelState> {
		Arc::clone(&self.state.borrow().look)
	}
}

/// The bounds of `model` where its nodes put it at load; with nothing
/// visible (no geometry, or all of it under hidden nodes) the cube from
/// −1 to 1, so the camera and the author's viewpoint still take place.
fn bounds(model: &Model) -> Bounds {
	model
		.bounds()
		.map_or(Bounds { min: Vec3::splat(-1.0), max: Vec3::splat(1.0) }, |[min, max]| Bounds {
			min,
			max,
		})
}

/// `world`'s described viewpoints: (index, description).
fn described(world: &World) -> Vec<(usize, String)> {
	world
		.mesh()
		.viewpoints
		.iter()
		.enumerate()
		.filter(|(_, v)| !v.description.is_empty())
		.map(|(at, v)| (at, v.description.clone()))
		.collect()
}

/// Model space ← `viewpoint`'s frame (its position and orientation).
fn frame_of(viewpoint: &Viewpoint) -> Mat4 {
	let at = Viewer::at(viewpoint);
	Mat4::from_rotation_translation(at.orientation, at.position)
}

/// Builds the live scene's model again from its world's mesh and images;
/// the vertex edits start over and the next frame draws the pose afresh.
fn rebuild(st: &mut State) {
	let Some(scene) = &mut st.scene else {
		return;
	};
	let built = build(scene.world.mesh(), &scene.textures);
	scene.generation = scene.world.generation();
	scene.patched.clear();
	scene.pose = None;
	let viewpoint = scene.viewpoint.clone();
	st.frame(bounds(&built.model), viewpoint);
	st.built = Some(built);
}

/// Advances the live scene to document time `now` ms: first-person travel,
/// the world's tick seen from the camera, a rebuild when its geometry
/// changed shape, the bound viewpoint and navigation, and the state the
/// pose draws under; true while it keeps changing.
fn live(st: &mut State, now: f64) -> bool {
	let time = st.time(now);
	let mut moving = false;
	if let Some(gait) = st.mode.gait() {
		let held = st.keys.held();
		let State { rover, scene, .. } = st;
		if let Some(scene) = scene {
			let navigation = scene.navigation.clone();
			moving |= rover.tick(&mut scene.world, now, time, held, &navigation, gait);
		}
	}
	let (position, orientation) = st.view();
	let m = st.matrices(st.aspect);
	let viewer = Viewer { position, orientation, clip: m.clip, aspect: st.aspect };
	let Some(scene) = &mut st.scene else {
		return moving;
	};
	scene.world.tick(time, &viewer);
	if scene.world.generation() != scene.generation {
		rebuild(st);
	}
	follow(st, now);
	navigate(st);
	draw_pose(st);
	st.collect();
	moving || st.scene.as_ref().is_some_and(|s| s.world.animating())
}

/// Follows the bound viewpoint (6.53): a jump shows it, an un-jump restores
/// the user's view relative to it (its home still the authored one), a
/// binding without a jump keeps the view where it is, and a bound
/// viewpoint that moves (or whose frame does) carries the view along. A
/// pose change that touches none of these leaves the camera be.
fn follow(st: &mut State, now: f64) {
	let Some(scene) = &st.scene else {
		return;
	};
	let bound = scene.world.stacks().viewpoint.last().copied();
	let Some(BoundView { viewpoint, jump }) = scene.world.pose().viewpoint.clone() else {
		return;
	};
	let rebound = bound != scene.bound;
	let before = scene.viewpoint.clone();
	if jump.is_none() && !rebound && before.as_ref() == Some(&viewpoint) {
		return;
	}
	let Some(bounds) = st.framed.as_ref().map(|(b, _)| *b) else {
		return;
	};
	let aspect = st.aspect;
	if let Some(to) = jump {
		if to == viewpoint {
			st.orbit.frame(bounds, Some(&viewpoint));
			st.orbit.home(now, true);
			st.rover.jump(&viewpoint);
		} else {
			// Un-jump: the camera sits at the restored view.
			let at = Viewer::at(&to);
			st.orbit.frame(bounds, Some(&viewpoint));
			st.orbit.place(at.position, at.orientation, aspect);
			st.rover.rehome(&viewpoint);
			st.rover.place(at.position, at.orientation);
		}
	} else if rebound {
		let (eye, rotation) = st.view();
		st.orbit.frame(bounds, Some(&viewpoint));
		st.orbit.place(eye, rotation, aspect);
		st.rover.rehome(&viewpoint);
		st.rover.place(eye, rotation);
	} else {
		let delta = before.map_or(Mat4::IDENTITY, |b| frame_of(&viewpoint) * frame_of(&b).inverse());
		st.orbit.carry(delta);
		st.orbit.frame(bounds, Some(&viewpoint));
		st.rover.follow(&viewpoint, delta);
	}
	st.framed = Some((bounds, Some(viewpoint.clone())));
	if let Some(scene) = &mut st.scene {
		scene.bound = bound;
		scene.viewpoint = Some(viewpoint);
	}
}

/// Takes up the bound navigation (6.29): its clip planes, and on a new type
/// list, the modes it allows and its first.
fn navigate(st: &mut State) {
	let Some(scene) = &mut st.scene else {
		return;
	};
	let Some(navigation) = scene.world.pose().navigation.clone() else {
		return;
	};
	if navigation == scene.navigation {
		return;
	}
	let retyped = navigation.types != scene.navigation.types;
	scene.navigation = navigation;
	let first = retyped.then(|| {
		let (allowed, first) = modes(&scene.navigation.types);
		scene.modes = allowed;
		first
	});
	let depth = st.depth();
	st.orbit.set_depth(depth);
	if let Some(first) = first {
		st.switch(first);
	}
}

/// Converts the scene's pose to the state the model draws under when it
/// changed (its version moved, vertices were patched, or the model was
/// rebuilt).
fn draw_pose(st: &mut State) {
	let (Some(scene), Some(built)) = (&mut st.scene, &st.built) else {
		return;
	};
	let pose = scene.world.pose();
	for patch in &pose.patches {
		if let Some((first, vertices)) = built.patch(patch) {
			scene.patched.insert(first, vertices);
		}
	}
	if scene.pose == Some(pose.version) && pose.patches.is_empty() {
		return;
	}
	scene.pose = Some(pose.version);
	st.version += 1;
	let vertices = scene
		.patched
		.iter()
		.map(|(&first, v)| (first, v.clone()))
		.collect();
	st.look = Arc::new(built.state(pose, vertices, st.version));
}

/// Marks the stage's element for repaint, when it is in the document.
fn repaint(doc: &mut Document, st: &State) {
	if let Some(node) = st.node.filter(|&n| doc.contains(n)) {
		doc.mark_paint(node);
	}
}

/// Clears what the pointer over the scene set: the hand, the title.
fn release(doc: &mut Document, st: &State) {
	let Some(node) = st.node.filter(|&n| doc.contains(n)) else {
		return;
	};
	doc.style(node).clear(Property::Cursor);
	doc.remove_attr(node, "title");
}

/// The stage element's content: the stage's state, shared with its input
/// handlers and [`ModelStage`]. Drawn over the content box, so the default
/// ink holds.
struct StagePaint(Rc<RefCell<State>>);

impl Painted for StagePaint {
	/// Advances the scene and the camera's motion and draws the model over
	/// the content box.
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let mut st = self.0.borrow_mut();
		st.base.sync(cx.style, "--m3d-base");
		let rect = cx.content.raw();
		if st.built.is_none() || rect.w <= 0.0 || rect.h <= 0.0 {
			return;
		}
		let (moving, m) = step(&mut st, cx.now, rect.w / rect.h);
		if moving {
			cx.request_frame();
		}
		let Some(model) = st.built.as_ref().map(|b| Arc::clone(&b.model)) else {
			return;
		};
		let view = ModelView {
			clip:       m.clip,
			view:       m.view,
			base:       st.base.get(BASE),
			point_size: POINT_SIZE,
		};
		st.render
			.draw(cx.scene, rect, Radii::default(), &model, &view, &st.look);
	}
}

/// One frame at document time `now` ms in a viewport of `aspect`: the
/// camera's fling or flight, the live scene; whether anything still moves
/// and the matrices to draw with (kept for pointer rays).
fn step(st: &mut State, now: f64, aspect: f32) -> (bool, Matrices) {
	st.aspect = aspect;
	if let Some(last) = st.spin
		&& st.mode.gait().is_none()
	{
		if st.drag.is_none() {
			#[expect(clippy::cast_possible_truncation, reason = "seconds within a frame")]
			let dt =
				last.map_or(0.0, |last| (((now - last) / 1000.0) as f32).clamp(0.0, SPIN_MAX_STEP));
			st.orbit.rotate(Vec2::new(SPIN_PX_PER_S * dt, 0.0));
		}
		st.spin = Some(Some(now));
	}
	let spinning = st.spin.is_some() && st.mode.gait().is_none();
	let mut moving = (st.mode.gait().is_none() && st.orbit.tick(now)) || spinning;
	if st.scene.is_some() {
		moving |= live(st, now);
	}
	let m = st.matrices(aspect);
	st.clip = m.clip;
	(moving, m)
}

/// The model-space ray under the pointer at viewport `at`: from the near
/// plane, unit direction.
fn ray(doc: &mut Document, st: &State, at: Vec2) -> Option<(Vec3, Vec3)> {
	let node = st.node.filter(|&n| doc.contains(n))?;
	let r = doc.rect(node).raw();
	if r.w <= 0.0 || r.h <= 0.0 {
		return None;
	}
	let x = (at.x - r.x) / r.w * 2.0 - 1.0;
	let y = 1.0 - (at.y - r.y) / r.h * 2.0;
	let unclip = st.clip.inverse();
	let near = unclip.project_point3(Vec3::new(x, y, 0.0));
	let far = unclip.project_point3(Vec3::new(x, y, 1.0));
	let direction = (far - near).try_normalize()?;
	near.is_finite().then_some((near, direction))
}

/// Hands the pointer at `ev` to the scene's sensors and anchors (4.6.7),
/// `down` the button, `over` whether it is over the stage; None without a
/// scene or a ray, else whether a sensor or anchor has it.
fn point(doc: &mut Document, st: &mut State, ev: &Event, down: bool, over: bool) -> Option<bool> {
	st.scene.as_ref()?;
	let (origin, direction) = ray(doc, st, Vec2::new(ev.x, ev.y))?;
	let time = st.time(ev.time);
	let pointer = Pointer { origin, direction, down, over_stage: over };
	let took = st.scene.as_mut()?.world.pointer(time, &pointer);
	st.collect();
	Some(took)
}

/// The pointer moved over the stage without a drag: the scene's sensors
/// see it, and over sensor geometry the cursor is a hand with an anchor's
/// description as the title.
fn hover(doc: &mut Document, st: &mut State, ev: &Event) {
	let Some(over) = point(doc, st, ev, false, true) else {
		return;
	};
	let title = if over {
		let ray = ray(doc, st, Vec2::new(ev.x, ev.y));
		let scene = st.scene.as_ref();
		ray.and_then(|(o, d)| scene?.world.pick(o, d))
			.and_then(|hit| hit.description)
	} else {
		None
	};
	let Some(scene) = &mut st.scene else {
		return;
	};
	let hover = (over, title);
	let changed = scene.hover != hover;
	if changed {
		scene.hover = hover;
		if let Some(node) = st.node.filter(|&n| doc.contains(n)) {
			let (over, title) = &scene.hover;
			if *over {
				doc.style(node).text(Property::Cursor, "pointer");
			} else {
				doc.style(node).clear(Property::Cursor);
			}
			match title {
				Some(title) => doc.set_attr(node, "title", title.clone()),
				None => doc.remove_attr(node, "title"),
			}
		}
	}
	if over || changed {
		repaint(doc, st);
	}
}

/// A press: on sensor geometry the sensor takes it; else the primary
/// button orbits (pans with ⇧) or turns the first-person view (travels with
/// ⇧), the middle one pans or travels; NONE takes no drag.
fn down(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let shifted = match ev.button {
		PointerButton::Primary => ev.mods.shift,
		PointerButton::Auxiliary => true,
		_ => return,
	};
	let mut st = state.borrow_mut();
	if st.built.is_none() {
		return;
	}
	let sensor =
		ev.button == PointerButton::Primary && point(doc, &mut st, ev, true, true) == Some(true);
	let grip = match (sensor, st.mode, shifted) {
		(true, ..) => Grip::Sensor,
		(false, Navigate::None, _) => return,
		(false, Navigate::Examine, false) => Grip::Orbit,
		(false, Navigate::Examine, true) => Grip::Pan,
		(false, Navigate::Walk | Navigate::Fly, false) => Grip::Look,
		(false, Navigate::Walk | Navigate::Fly, true) => Grip::Travel,
	};
	ev.prevent();
	st.orbit.stop();
	st.rover.stop();
	st.drag = Some(Drag { last: Vec2::new(ev.x, ev.y), grip });
	st.velocity.reset();
	st.velocity.add(ev.time, f64::from(ev.x), f64::from(ev.y));
	doc.focus(ev.current);
	doc.set_pointer_capture(ev.current);
	doc.add_class(ev.current, "dragging");
	repaint(doc, &st);
}

/// The pointer moved: a drag moves what it holds by the distance moved; no
/// drag, the scene's sensors see it.
fn moved(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	let Some(drag) = st.drag else {
		hover(doc, &mut st, ev);
		return;
	};
	let at = Vec2::new(ev.x, ev.y);
	let delta = at - drag.last;
	st.drag = Some(Drag { last: at, ..drag });
	st.velocity.add(ev.time, f64::from(ev.x), f64::from(ev.y));
	match drag.grip {
		Grip::Sensor => {
			point(doc, &mut st, ev, true, true);
		},
		Grip::Pan => {
			let view = st.node.map_or(Vec2::ONE, |n| {
				let s = doc.box_size(n);
				Vec2::from(s)
			});
			st.orbit.pan(delta, view);
		},
		Grip::Orbit => st.orbit.rotate(delta),
		Grip::Look => {
			let up = st.scene.as_ref().map_or(Vec3::Y, |s| -s.world.down());
			st.rover.look(delta, up);
		},
		Grip::Travel => {
			travel(&mut st, ev.time, Vec3::new(delta.x, 0.0, -delta.y) * DRAG_SECONDS);
		},
	}
	repaint(doc, &st);
}

/// First-person travel by `seconds` (right, up, ahead) of the scene's
/// speed at document time `now` ms.
fn travel(st: &mut State, now: f64, seconds: Vec3) {
	let Some(gait) = st.mode.gait() else {
		return;
	};
	let time = st.time(now);
	let State { rover, scene, .. } = st;
	if let Some(scene) = scene {
		let navigation = scene.navigation.clone();
		let motion = seconds * navigation.speed.max(0.0);
		rover.travel(&mut scene.world, time, motion, &navigation, gait);
	}
}

/// The pointer lifted: a sensor drag ends, an orbit flings on at the
/// release speed.
fn up(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	let Some(drag) = st.drag.take() else {
		// A press NONE left alone (or another button) lifts: the sensors
		// see the release.
		if point(doc, &mut st, ev, false, true) == Some(true) {
			repaint(doc, &st);
		}
		return;
	};
	doc.remove_class(ev.current, "dragging");
	// The sensors see every release, whatever the press dragged.
	point(doc, &mut st, ev, false, true);
	if matches!(drag.grip, Grip::Orbit) {
		let velocity = st.velocity.velocity(ev.time);
		st.orbit.fling(velocity.as_vec2(), ev.time);
	}
	repaint(doc, &st);
}

/// The press ended without a release: the drag stops where it is (a
/// sensor's drag ends as on a release).
fn lost(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	let Some(drag) = st.drag.take() else {
		return;
	};
	if drag.grip == Grip::Sensor {
		point(doc, &mut st, ev, false, true);
	}
	st.orbit.release();
	if let Some(node) = st.node.filter(|&n| doc.contains(n)) {
		doc.remove_class(node, "dragging");
	}
	repaint(doc, &st);
}

/// The pointer left the stage: the sensors lose it, the hand and title go.
fn left(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	if st.drag.is_some() {
		return;
	}
	if point(doc, &mut st, ev, false, false).is_some() {
		if let Some(scene) = &mut st.scene {
			scene.hover = (false, None);
		}
		release(doc, &st);
		repaint(doc, &st);
	}
}

/// A double-click or two-finger double tap: fly home.
fn home(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	if ev.kind == EventKind::DblClick && ev.button != PointerButton::Primary {
		return;
	}
	let mut st = state.borrow_mut();
	if st.built.is_none() {
		return;
	}
	ev.prevent();
	st.home(ev.time);
	repaint(doc, &st);
}

/// Wheel and two-finger scroll, per [`Wheel`]: EXAMINE zooms or orbits, the
/// first-person modes travel, NONE lets the page have it. A gesture the
/// stage takes is consumed whole: its later steps and the momentum coasting
/// on after the fingers lift stay the stage's even once ⌘/Ctrl is let go,
/// so a zoom never scrolls the page around the model.
fn wheel(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	if st.built.is_none() || st.mode == Navigate::None {
		return;
	}
	// A trackpad scroll's first step or a mouse tick starts a new gesture.
	let coasting = ev.momentum != ScrollPhase::None;
	if ev.phase == ScrollPhase::Began || (ev.phase == ScrollPhase::None && !coasting) {
		st.claim = None;
	}
	let chord = ev.mods.primary || ev.mods.secondary;
	let claim = match (st.claim, st.wheel, chord, ev.precise) {
		(Some(claim), ..) => claim,
		(None, _, true, _) | (None, Wheel::Capture, false, false) => Claim::Zoom,
		(None, Wheel::Capture, false, true) => Claim::Orbit,
		(None, Wheel::Pass, false, _) => return,
	};
	st.claim = Some(claim);
	ev.prevent();
	ev.stop();
	let delta = ev.delta;
	match (claim, st.mode.gait()) {
		(Claim::Zoom, _) if coasting => return,
		(Claim::Zoom, Some(_)) => {
			travel(&mut st, ev.time, Vec3::new(0.0, 0.0, -delta.y * WHEEL_SECONDS));
		},
		(Claim::Zoom, None) => {
			let rate = if ev.precise { PRECISE_ZOOM } else { WHEEL_ZOOM };
			st.orbit.zoom((-delta.y * rate).exp());
		},
		// Natural scrolling: the view turns the way the fingers move.
		(Claim::Orbit, Some(_)) => {
			let up = st.scene.as_ref().map_or(Vec3::Y, |s| -s.world.down());
			st.rover.look(-delta, up);
		},
		(Claim::Orbit, None) => {
			st.orbit.stop();
			st.orbit.rotate(-delta);
		},
	}
	repaint(doc, &st);
}

/// Pinch: zoom, or first person, travel.
fn magnify(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let mut st = state.borrow_mut();
	if st.built.is_none() || st.mode == Navigate::None || !ev.scale.is_finite() || ev.scale <= 0.0 {
		return;
	}
	ev.prevent();
	ev.stop();
	match st.mode.gait() {
		Some(_) => travel(&mut st, ev.time, Vec3::new(0.0, 0.0, ev.scale.ln() * PINCH_SECONDS)),
		None => st.orbit.zoom(ev.scale),
	}
	repaint(doc, &st);
}

/// The stage's keys (see the module docs); none with ⌘, Ctrl or ⌥, which
/// stay the app's.
fn key(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	let mods = press.mods;
	if mods.primary || mods.secondary || mods.alt {
		return;
	}
	let mut st = state.borrow_mut();
	if st.built.is_none() {
		return;
	}
	let latin = press.latin_key();
	let handled = match (&latin, st.mode) {
		(Key::PageUp | Key::PageDown, _) if st.scene.is_some() => {
			cycle(&mut st, ev.time, latin == Key::PageDown);
			true
		},
		(Key::Char('n' | 'N'), _) if st.scene.as_ref().is_some_and(|s| s.modes.len() > 1) => {
			let modes = st.scene.as_ref().map_or_default(|s| s.modes.clone());
			let at = modes
				.iter()
				.position(|m| *m == st.mode)
				.map_or_default(|at| at + 1);
			st.switch(modes[at % modes.len()]);
			release(doc, &st);
			true
		},
		(Key::Char('0') | Key::Home, _) => {
			st.home(ev.time);
			true
		},
		(_, Navigate::None) => false,
		(_, Navigate::Examine) => examine_key(doc, &mut st, press.key, latin, mods.shift),
		(_, Navigate::Walk | Navigate::Fly) => {
			rove_key(&mut st, ev.time, press.key, latin, mods.shift)
		},
	};
	if handled {
		ev.prevent();
		ev.stop();
		repaint(doc, &st);
	}
}

/// EXAMINE's keys: arrows orbit (pan with ⇧), `+`/`−` zoom.
fn examine_key(doc: &Document, st: &mut State, key: Key, latin: Key, shift: bool) -> bool {
	let arrow = match key {
		Key::Left => Some(Vec2::new(-1.0, 0.0)),
		Key::Right => Some(Vec2::new(1.0, 0.0)),
		Key::Up => Some(Vec2::new(0.0, -1.0)),
		Key::Down => Some(Vec2::new(0.0, 1.0)),
		_ => None,
	};
	match (arrow, latin) {
		(Some(arrow), _) if shift => {
			let view = st.node.map_or(Vec2::ONE, |n| {
				let s = doc.box_size(n);
				Vec2::from(s)
			});
			st.orbit.pan(arrow * view * ARROW_PAN, view);
		},
		(Some(arrow), _) => st.orbit.rotate(arrow * ARROW_PX),
		(None, Key::Char('=' | '+')) => st.orbit.zoom(KEY_ZOOM),
		(None, Key::Char('-')) => st.orbit.zoom(1.0 / KEY_ZOOM),
		_ => return false,
	}
	true
}

/// WALK's and FLY's keys: travel keys held (see [`Keys`]), `+`/`−` step.
fn rove_key(st: &mut State, now: f64, key: Key, latin: Key, shift: bool) -> bool {
	let bits = Keys::of(key, Some(shift)) | Keys::of(latin, Some(shift));
	if bits != 0 {
		st.keys.0 |= bits;
		st.rover.stop();
		return true;
	}
	let step = match latin {
		Key::Char('=' | '+') => KEY_SECONDS,
		Key::Char('-') => -KEY_SECONDS,
		_ => return false,
	};
	travel(st, now, Vec3::new(0.0, 0.0, step));
	true
}

/// A key lifted: travel it held stops.
fn key_up(doc: &mut Document, state: &RefCell<State>, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	let mut st = state.borrow_mut();
	let bits = lifted(&press);
	if st.keys.0 & bits != 0 {
		st.keys.0 &= !bits;
		repaint(doc, &st);
	}
}

/// The travel lifting the key of `press` stops: what the key holds pressed
/// alone, as travel starts ([`key`]). The modifiers held by now are no part
/// of it, nor what a layout reads their chord as (⌘ on Dvorak – QWERTY ⌘'s
/// `,` is ⌘W, and no W coming up).
fn lifted(press: &KeyPress) -> u8 {
	let alone = press.us_char().map_or(press.key, Key::Char);
	Keys::of(press.key, None) | Keys::of(alone, None)
}

/// Focus left the stage: every held travel key stops.
fn blur(_doc: &mut Document, state: &RefCell<State>, _ev: &mut Event) {
	state.borrow_mut().keys = Keys::default();
}

/// Binds the next (or previous) described viewpoint after the bound one.
fn cycle(st: &mut State, now: f64, next: bool) {
	let time = st.time(now);
	let Some(scene) = &mut st.scene else {
		return;
	};
	let list = described(&scene.world);
	if list.is_empty() {
		return;
	}
	let bound = scene.world.bound_viewpoint();
	let at = bound.and_then(|b| list.iter().position(|(i, _)| *i == b));
	let pick = match (at, next) {
		(Some(at), true) => (at + 1) % list.len(),
		(Some(at), false) => (at + list.len() - 1) % list.len(),
		(None, true) => 0,
		(None, false) => list.len() - 1,
	};
	scene.world.bind_viewpoint(time, list[pick].0);
}

#[cfg(test)]
mod tests {
	use stencil_math::Size;
	use stencil_mesh::{Files, Input};
	use stencil_ui::{Document, InputEvent, Modifiers, Pointer as Device, Tag};

	use super::*;

	/// The stage's size, CSS px.
	const SIZE: Size = Size::new(400.0, 300.0);

	/// ⌘ on Dvorak – QWERTY ⌘'s `,` is ⌘W to the layout, and W walks: the
	/// chord's key coming up is not the W held to walk.
	#[test]
	fn a_chords_key_coming_up_stops_no_travel_key_the_layout_reads_it_as() {
		use stencil_ui::{Code, Physical};
		let press = |key, code, mods, chord| KeyPress {
			key: Key::Char(key),
			mods,
			physical: Physical { code, unshifted: Some(key), chord },
		};
		let cmd = Modifiers { primary: true, ..Modifiers::default() };
		assert_eq!(lifted(&press('w', Code::Comma, Modifiers::default(), None)), Keys::FORWARD);
		assert_eq!(lifted(&press(',', Code::KeyW, cmd, Some('w'))), 0);
		// Russian `ц` on the US W key walks, and stops though ⌘ went down
		// since.
		assert_eq!(lifted(&press('ц', Code::KeyW, cmd, Some('w'))), Keys::FORWARD);
	}

	/// A stage running the VRML scene `body`, one frame drawn at time 0, on
	/// the clock the headless harness pins (VRML time from [`EPOCH`]).
	fn open(body: &str) -> (Document, ModelStage, NodeId) {
		stencil_time::clock::pin(jiff::Timestamp::constant(1_790_510_400, 0), 7);
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		let root = doc.body();
		let node = doc.create(Tag::Div);
		doc.append(root, node);
		doc.style(node)
			.set(Property::Width, SIZE.w)
			.set(Property::Height, SIZE.h);
		let stage = ModelStage::new(Wheel::Capture);
		stage.mount(&mut doc, node);
		let source = format!("#VRML V2.0 utf8\n{body}\n");
		let world =
			World::parse(source.as_bytes(), Input::Complete, &Files::default()).expect("parses");
		let built = build(world.mesh(), &Textures::default());
		stage.show_world(&mut doc, world, Textures::default(), built);
		frame(&stage, 0.0);
		(doc, stage, node)
	}

	/// Draws a frame at document time `now` ms (without a GPU).
	fn frame(stage: &ModelStage, now: f64) {
		step(&mut stage.state.borrow_mut(), now, SIZE.w / SIZE.h);
	}

	/// The camera's eye.
	fn eye(stage: &ModelStage) -> Vec3 {
		stage.state.borrow().view().0
	}

	/// Where model point `p` shows, viewport px.
	fn px(doc: &mut Document, stage: &ModelStage, node: NodeId, p: Vec3) -> Vec2 {
		let r = doc.rect(node).raw();
		let n = stage.state.borrow().clip.project_point3(p);
		Vec2::new(r.x + f32::midpoint(n.x, 1.0) * r.w, r.y + f32::midpoint(1.0, -n.y) * r.h)
	}

	fn input(doc: &mut Document, event: InputEvent) {
		doc.handle_input(event);
	}

	/// A primary-button drag from `from` to `to`, viewport px.
	fn drag(doc: &mut Document, from: Vec2, to: Vec2, during: impl Fn(&mut Document)) {
		let (pointer, mods) = (Device::MOUSE, Modifiers::default());
		let (x, y) = (from.x, from.y);
		let button = PointerButton::Primary;
		input(doc, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		for k in 1..=4u8 {
			let s = f32::from(k) / 4.0;
			let (x, y) = (from.x + (to.x - from.x) * s, from.y + (to.y - from.y) * s);
			input(doc, InputEvent::PointerMove { x, y, pointer, mods });
		}
		during(doc);
		let (x, y) = (to.x, to.y);
		input(doc, InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	fn press(doc: &mut Document, key: Key) {
		let event = InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		};
		input(doc, event);
	}

	fn near(a: Vec3, b: Vec3) -> bool {
		a.distance(b) < 1e-3
	}

	#[test]
	fn navigation_types_choose_the_modes_and_the_first() {
		let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		use Navigate::{Examine, Fly, None, Walk};
		assert_eq!(modes(&names(&["WALK", "ANY"])), (vec![Examine, Walk, Fly], Walk));
		assert_eq!(modes(&names(&["EXAMINE", "NONE"])), (vec![Examine, None], Examine));
		assert_eq!(modes(&names(&["FLY"])), (vec![Fly], Fly));
		assert_eq!(modes(&names(&["HELICOPTER", "walk"])), (vec![Examine, Walk, Fly], Examine));
		// No NavigationInfo: the spec's default, WALK with ANY.
		let (_, stage, _) = open("Shape { geometry Box {} }");
		assert_eq!((stage.mode(), stage.modes()), (Walk, vec![Examine, Walk, Fly]));
	}

	#[test]
	fn the_state_is_new_only_when_the_scene_changes() {
		let (_, stage, _) = open("NavigationInfo { type \"EXAMINE\" } Shape { geometry Box {} }");
		let first = stage.look();
		frame(&stage, 100.0);
		frame(&stage, 200.0);
		assert!(Arc::ptr_eq(&first, &stage.look()), "a still scene keeps its state");

		let (_, stage, _) = open(
			"NavigationInfo { type \"EXAMINE\" }\nDEF T Transform { children Shape { geometry Box {} \
			 } }\nDEF C TimeSensor { loop TRUE }\nDEF P PositionInterpolator { key [0 1] keyValue [0 \
			 0 0, 4 0 0] }\nROUTE C.fraction_changed TO P.set_fraction\nROUTE P.value_changed TO \
			 T.set_translation",
		);
		let before = stage.look();
		frame(&stage, 250.0);
		let after = stage.look();
		assert!(after.version > before.version);
		assert_ne!(after.nodes, before.nodes, "the transform moved");
		frame(&stage, 250.0);
		assert!(Arc::ptr_eq(&after, &stage.look()), "the same time draws the same state");
	}

	#[test]
	fn none_takes_no_drag_and_examine_does() {
		let (mut doc, stage, node) =
			open("NavigationInfo { type \"NONE\" } Shape { geometry Box {} }");
		assert_eq!((stage.mode(), stage.modes()), (Navigate::None, vec![Navigate::None]));
		let start = eye(&stage);
		let r = doc.rect(node).raw();
		let (from, to) = (r.origin() + 20.0, r.origin() + Vec2::new(200.0, 120.0));
		drag(&mut doc, from, to, |_| {});
		frame(&stage, 16.0);
		assert_eq!(eye(&stage), start);
		assert!(!stage.touched());

		let (mut doc, stage, node) =
			open("NavigationInfo { type \"EXAMINE\" } Shape { geometry Box {} }");
		let start = eye(&stage);
		let r = doc.rect(node).raw();
		drag(&mut doc, r.origin() + 20.0, r.origin() + Vec2::new(200.0, 120.0), |_| {});
		frame(&stage, 16.0);
		assert_ne!(eye(&stage), start);
		assert!(stage.touched());
	}

	#[test]
	fn binding_jumps_to_a_jump_viewpoint_and_keeps_the_view_for_another() {
		let (mut doc, stage, node) = open(
			"NavigationInfo { type \"EXAMINE\" }\nViewpoint { position 0 0 10 description \"front\" \
			 }\nViewpoint { position 5 0 10 description \"right\" }\nViewpoint { position -5 0 10 \
			 jump FALSE description \"left\" }\nViewpoint { position 0 9 0 }\nShape { geometry Box \
			 {} }",
		);
		assert!(near(eye(&stage), Vec3::new(0.0, 0.0, 10.0)));
		let list: Vec<usize> = stage.viewpoints().iter().map(|(at, _)| *at).collect();
		assert_eq!(list, [0, 1, 2], "undescribed viewpoints are not listed");
		stage.bind_viewpoint(&mut doc, 1);
		frame(&stage, 16.0);
		assert_eq!(stage.bound_viewpoint(), Some(1));
		assert!(near(eye(&stage), Vec3::new(5.0, 0.0, 10.0)), "{}", eye(&stage));
		stage.bind_viewpoint(&mut doc, 2);
		frame(&stage, 32.0);
		assert_eq!(stage.bound_viewpoint(), Some(2));
		assert!(near(eye(&stage), Vec3::new(5.0, 0.0, 10.0)), "jump FALSE keeps the view");
		// Home is the bound viewpoint.
		stage.reset(&mut doc);
		stage.state.borrow_mut().orbit.settle();
		assert!(near(eye(&stage), Vec3::new(-5.0, 0.0, 10.0)), "{}", eye(&stage));
		// PageUp binds the previous described one.
		doc.focus(node);
		press(&mut doc, Key::PageUp);
		frame(&stage, 48.0);
		assert_eq!(stage.bound_viewpoint(), Some(1));
		assert!(near(eye(&stage), Vec3::new(5.0, 0.0, 10.0)));
	}

	#[test]
	fn the_authored_viewpoint_applies_with_nothing_visible() {
		let (_, stage, _) = open(
			"NavigationInfo { type \"EXAMINE\" }\nViewpoint { position 3 0 10 }\nDEF S Switch { \
			 whichChoice -1 choice Shape { geometry Box {} } }\nDEF C TimeSensor { loop TRUE \
			 cycleInterval 1 }\nDEF I IntegerSequencer { key [0 0.5] keyValue [-1 0] }\nROUTE \
			 C.fraction_changed TO I.set_fraction\nROUTE I.value_changed TO S.set_whichChoice",
		);
		assert!(near(eye(&stage), Vec3::new(3.0, 0.0, 10.0)), "{}", eye(&stage));
		assert!(stage.state.borrow().framed.is_some(), "follow can run");
		frame(&stage, 600.0);
		assert!(near(eye(&stage), Vec3::new(3.0, 0.0, 10.0)), "{}", eye(&stage));
	}

	#[test]
	fn a_pose_change_elsewhere_leaves_the_camera_be() {
		let (_, stage, _) = open(
			"NavigationInfo { type \"EXAMINE\" }\nViewpoint { position 0 0 10 }\nShape { appearance \
			 Appearance { material DEF M Material {} } geometry Box {} }\nDEF C TimeSensor { loop \
			 TRUE }\nDEF P ColorInterpolator { key [0 1] keyValue [1 0 0, 0 0 1] }\nROUTE \
			 C.fraction_changed TO P.set_fraction\nROUTE P.value_changed TO M.set_diffuseColor",
		);
		{
			let orbit = &mut stage.state.borrow_mut().orbit;
			orbit.zoom(2.0);
			orbit.settle();
		}
		let zoomed = eye(&stage);
		assert!(!near(zoomed, Vec3::new(0.0, 0.0, 10.0)));
		for at in 1..5 {
			frame(&stage, f64::from(at) * 100.0);
			assert!(near(eye(&stage), zoomed), "{}", eye(&stage));
		}
	}

	#[test]
	fn a_moving_viewpoint_carries_the_view() {
		let (_, stage, _) = open(
			"NavigationInfo { type \"EXAMINE\" }\nDEF T Transform { children Viewpoint { position 0 \
			 0 10 } }\nShape { geometry Box {} }\nDEF C TimeSensor { loop TRUE }\nDEF P \
			 PositionInterpolator { key [0 1] keyValue [0 0 0, 4 0 0] }\nROUTE C.fraction_changed TO \
			 P.set_fraction\nROUTE P.value_changed TO T.set_translation",
		);
		frame(&stage, 500.0);
		assert!(near(eye(&stage), Vec3::new(2.0, 0.0, 10.0)), "{}", eye(&stage));
		// Moved away by the user, the view still travels with it.
		{
			let orbit = &mut stage.state.borrow_mut().orbit;
			orbit.zoom(2.0);
			orbit.settle();
		}
		let zoomed = eye(&stage);
		frame(&stage, 750.0);
		assert!(near(eye(&stage), zoomed + Vec3::new(1.0, 0.0, 0.0)), "{}", eye(&stage));
	}

	#[test]
	fn a_press_on_a_touch_sensor_drags_the_sensor_and_anchors_open() {
		let (mut doc, stage, node) = open(
			"NavigationInfo { type \"EXAMINE\" }\nTransform { translation -2 0 0 children [ \
			 TouchSensor {} Shape { geometry Box {} } ] }\nTransform { translation 2 0 0 children \
			 Anchor { url \"next.wrl#far\" description \"Next room\" children Shape { geometry Box \
			 {} } } }",
		);
		let sensor = px(&mut doc, &stage, node, Vec3::new(-2.0, 0.0, 0.5));
		let anchor = px(&mut doc, &stage, node, Vec3::new(2.0, 0.0, 0.5));
		// Hovering: a hand over the sensor, the anchor's description as title.
		let (pointer, mods) = (Device::MOUSE, Modifiers::default());
		let Vec2 { x, y } = anchor;
		input(&mut doc, InputEvent::PointerMove { x, y, pointer, mods });
		let title = doc
			.attr(node, "title")
			.and_then(|v| v.text())
			.map(|t| t.into_owned());
		assert_eq!(title.as_deref(), Some("Next room"));
		let Vec2 { x, y } = sensor;
		input(&mut doc, InputEvent::PointerMove { x, y, pointer, mods });
		assert!(
			stage
				.state
				.borrow()
				.scene
				.as_ref()
				.is_some_and(|s| s.hover == (true, None))
		);
		assert!(doc.attr(node, "title").is_none());
		// A drag from the sensor moves the sensor, not the camera.
		let start = eye(&stage);
		drag(&mut doc, sensor, sensor + Vec2::new(150.0, 60.0), |doc| {
			let _ = doc;
			assert_eq!(stage.state.borrow().drag.map(|d| d.grip), Some(Grip::Sensor));
		});
		frame(&stage, 16.0);
		assert_eq!(eye(&stage), start);
		assert!(!stage.touched());
		// A click on the anchor asks to open its file at its viewpoint.
		drag(&mut doc, anchor, anchor, |_| {});
		let opened = stage.actions();
		assert!(
			matches!(opened.as_slice(), [Action::Open { url, viewpoint, .. }]
				if url == "next.wrl" && viewpoint.as_deref() == Some("far")),
			"{opened:?}"
		);
		assert!(stage.actions().is_empty(), "collected once");
		// Off the sensor geometry, the drag orbits.
		let r = doc.rect(node).raw();
		drag(&mut doc, r.origin() + 10.0, r.origin() + Vec2::new(150.0, 60.0), |_| {});
		frame(&stage, 32.0);
		assert_ne!(eye(&stage), start);
	}
}
