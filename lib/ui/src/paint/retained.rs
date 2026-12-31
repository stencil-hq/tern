//! Sub-scenes painters record once and reuse while they hold
//! ([`super::PaintCx::retained`]): each a retained [`gfx::Fragment`] the
//! renderer keeps a canvas for, as fragment roots' recordings
//! ([`crate::retention::Recording::Fragment`]).

use std::sync::Arc;

use smallvec::SmallVec;
use stencil_hash::HashMap;

use crate::{NodeId, gfx};

/// Every node's retained sub-scenes by key, and the canvases of those
/// dropped since the last build.
#[derive(Default)]
pub struct Cache {
	/// Recordings by node, then by the painter's key.
	nodes:   HashMap<NodeId, HashMap<u64, Entry>>,
	/// Renderer canvases of dropped recordings, removed at the next build.
	removed: Vec<gfx::FragmentId>,
}

/// Coordinates and paint inputs the painter sees inside its recording.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Placement {
	pub(super) version:  u64,
	pub(super) env:      super::PaintEnvKey,
	pub(super) phase:    gfx::Vec2,
	pub(super) geometry: super::geometry::BoxGeom,
}

/// One retained sub-scene.
pub struct Entry {
	/// The renderer canvas its recordings draw into.
	id:        gfx::FragmentId,
	/// Version of the last recording made for `id` (0 before any): the next
	/// one takes the version after it, so the renderer replans its canvas.
	recorded:  u64,
	/// Inputs baked into `last`; excludes its external placement.
	placement: Option<Placement>,
	/// The last recording.
	last:      Option<Arc<gfx::Fragment>>,
	/// The recording before `last` while it records build after build (the
	/// renderer may still hold `last`; see `Emitter::record`).
	spare:     Option<Arc<gfx::Fragment>>,
	/// The images `last` samples with their versions then.
	images:    Vec<(gfx::ImageId, Option<u64>)>,
	/// An image `last` samples changed since it was recorded.
	stale:     bool,
	/// The build that last asked for it.
	used:      u64,
}

impl Entry {
	/// A key never recorded.
	fn new() -> Self {
		Self {
			id:        gfx::FragmentId::next(),
			recorded:  0,
			placement: None,
			last:      None,
			spare:     None,
			images:    Vec::new(),
			stale:     false,
			used:      0,
		}
	}

	/// The last recording if its painter inputs, local coordinates and
	/// sampled resources still match.
	pub(super) fn current(
		&self,
		placement: Placement,
		size: gfx::Size,
	) -> Option<&Arc<gfx::Fragment>> {
		self.last.as_ref().filter(|last| {
			!self.stale
				&& self.placement == Some(placement)
				&& last.size.w.to_bits() == size.w.to_bits()
				&& last.size.h.to_bits() == size.h.to_bits()
		})
	}

	/// Buffers for the next recording: the last one's unless the renderer
	/// still holds it, else the spare's; returns the recording to keep as
	/// the spare.
	pub(crate) fn take_buffers(&mut self) -> (gfx::Scene, Option<Arc<gfx::Fragment>>) {
		match self.last.take().map(Arc::try_unwrap) {
			Some(Ok(last)) => {
				self.spare = None;
				(last.scene, None)
			},
			held => {
				let scene = self.spare.take().and_then(Arc::into_inner).map_or_else(
					|| gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT),
					|spare| spare.scene,
				);
				(scene, held.and_then(Result::err))
			},
		}
	}

	/// Keeps `scene` recorded at `placement` over `size`, with the versions
	/// of its image dependencies; returns the fragment to draw.
	pub(super) fn store(
		&mut self,
		scene: gfx::Scene,
		spare: Option<Arc<gfx::Fragment>>,
		placement: Placement,
		size: gfx::Size,
		renderer: &gfx::Renderer,
	) -> &Arc<gfx::Fragment> {
		self.images.clear();
		for image in scene.own_image_dependencies() {
			if !self.images.iter().any(|&(known, _)| known == image) {
				self.images.push((image, renderer.image_version(image)));
			}
		}
		self.recorded += 1;
		self.placement = Some(placement);
		self.stale = false;
		self.spare = spare;
		self.last.insert(Arc::new(gfx::Fragment {
			id: self.id,
			version: self.recorded,
			size,
			origin: gfx::Vec2::ZERO,
			scene,
		}))
	}
}

impl Cache {
	/// `node`'s entry for `key` (created on first use), asked for in build
	/// `frame`.
	pub(crate) fn entry(&mut self, node: NodeId, key: u64, frame: u64) -> &mut Entry {
		let entry = self
			.nodes
			.entry(node)
			.or_default()
			.entry(key)
			.or_insert_with(Entry::new);
		entry.used = frame;
		entry
	}

	/// After `node` painted in build `frame`: drops the keys its paint did
	/// not ask for.
	pub(crate) fn painted(&mut self, node: NodeId, frame: u64) {
		if self.nodes.is_empty() {
			return;
		}
		let Self { nodes, removed } = self;
		let Some(entries) = nodes.get_mut(&node) else {
			return;
		};
		entries.retain(|_, entry| {
			let keep = entry.used == frame;
			if !keep {
				removed.push(entry.id);
			}
			keep
		});
		if entries.is_empty() {
			nodes.remove(&node);
		}
	}

	/// Drops `node`'s recordings (it went, or its content was replaced).
	pub(crate) fn forget(&mut self, node: NodeId) {
		if !self.nodes.is_empty()
			&& let Some(entries) = self.nodes.remove(&node)
		{
			self.removed.extend(entries.values().map(|entry| entry.id));
		}
	}

	/// Marks every recording stale.
	#[cfg(native)]
	pub(crate) fn stale_all(&mut self) {
		for entry in self
			.nodes
			.values_mut()
			.flat_map(|entries| entries.values_mut())
		{
			entry.stale = true;
		}
	}

	/// Marks stale the recordings whose sampled images changed; returns
	/// their nodes.
	pub(crate) fn stale_images(&mut self, renderer: &gfx::Renderer) -> SmallVec<[NodeId; 4]> {
		let mut nodes = SmallVec::new();
		for (&node, entries) in &mut self.nodes {
			let mut changed = false;
			for entry in entries.values_mut() {
				if !entry.stale
					&& entry
						.images
						.iter()
						.any(|&(image, version)| renderer.image_version(image) != version)
				{
					entry.stale = true;
					changed = true;
				}
			}
			if changed {
				nodes.push(node);
			}
		}
		nodes
	}

	/// Drops the renderer canvases of the recordings dropped since the last
	/// build.
	pub(crate) fn release(&mut self, renderer: &mut gfx::Renderer) {
		for id in self.removed.drain(..) {
			renderer.remove_fragment(id);
		}
	}
}
