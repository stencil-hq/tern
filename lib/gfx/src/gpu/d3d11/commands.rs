//! The recorder ([`Commands`]): a list of this backend's own commands,
//! recorded on any thread and replayed on the immediate context when
//! submitted ([`Immediate::replay`](super::context::Immediate::replay)).

use std::{ops::Range, sync::Arc};

use parking_lot::Mutex;
use stencil_color::PremulRgba;
use stencil_math::Rect;

use super::{
	Direct3D11,
	pipeline::Pipeline,
	resources::{Bindings, Buffer, Texture},
	stopwatch::Stopwatch,
};
use crate::gpu::{
	backend,
	types::{Load, MAX_DYNAMIC, PassDesc, Store, TextureCopy},
};

/// A pass's beginning, with what its end does.
#[derive(Debug)]
pub(super) struct Begin {
	pub color:   Texture,
	pub resolve: Option<Texture>,
	pub depth:   Option<Texture>,
	/// The color every texel becomes first.
	pub clear:   Option<PremulRgba>,
	/// The color's own texels are dropped at the end.
	pub discard: bool,
	/// The viewport's size: the whole attachment.
	pub size:    [u32; 2],
	/// The first scissor.
	pub area:    [u32; 4],
	pub stamp:   Option<Stamp>,
	/// For GPU debuggers; empty in release builds.
	pub label:   String,
}

/// Timestamps a pass writes.
#[derive(Debug)]
pub(super) struct Stamp {
	pub watch: Stopwatch,
	pub lap:   u32,
	pub begin: bool,
	pub end:   bool,
}

/// A texel copy between textures.
#[derive(Debug)]
pub(super) struct TexelCopy {
	pub src:       Texture,
	pub src_at:    [u32; 2],
	pub dst:       Texture,
	pub dst_at:    [u32; 2],
	pub size:      [u32; 2],
	pub layers:    u32,
	pub dst_layer: u32,
}

impl TexelCopy {
	/// `copy`, keeping its textures.
	pub(super) fn new(copy: &TextureCopy<'_, Direct3D11>) -> Self {
		Self {
			src:       copy.src.clone(),
			src_at:    copy.src_at,
			dst:       copy.dst.clone(),
			dst_at:    copy.dst_at,
			size:      copy.size,
			layers:    copy.layers,
			dst_layer: copy.dst_layer,
		}
	}
}

/// One recorded command.
#[derive(Debug)]
pub(super) enum Command {
	Begin(usize),
	End,
	Viewport(Rect),
	Scissor([u32; 4]),
	Pipeline(Pipeline),
	Bind {
		group:    u32,
		bindings: Bindings,
		/// Dynamic offsets, in the order of the group's dynamic entries.
		offsets:  [u32; MAX_DYNAMIC],
	},
	Vertices {
		slot:   u32,
		buffer: Buffer,
		offset: u32,
	},
	Indices {
		buffer: Buffer,
		offset: u32,
	},
	Draw {
		vertices:  Range<u32>,
		instances: Range<u32>,
	},
	DrawIndexed {
		indices:   Range<u32>,
		base:      i32,
		instances: Range<u32>,
	},
	Copy(usize),
}

/// Reuses empty recorder storage across recording and submission threads.
#[derive(Debug, Default)]
pub(super) struct Pool(Mutex<Vec<Recorded>>);

impl Pool {
	/// A recorder on this device, with spare storage when available.
	pub(super) fn recorder(self: &Arc<Self>) -> Commands {
		let recorded = self.0.lock().pop().unwrap_or_default();
		Commands { recorded, pool: Arc::clone(self) }
	}

	fn recycle(&self, mut recorded: Recorded) {
		let bytes = recorded.list.capacity() * size_of::<Command>()
			+ recorded.passes.capacity() * size_of::<Begin>()
			+ recorded.copies.capacity() * size_of::<TexelCopy>();
		// Do not retain capacity from unusually large frames.
		if bytes == 0 || bytes > 512 * 1024 {
			return;
		}
		recorded.list.clear();
		recorded.passes.clear();
		recorded.copies.clear();
		let mut idle = self.0.lock();
		if idle.len() < 16 {
			idle.push(recorded);
		}
	}
}

/// The compact command list and its larger payloads, indexed by command.
#[derive(Debug, Default)]
pub(super) struct Recorded {
	pub(super) list:   Vec<Command>,
	pub(super) passes: Vec<Begin>,
	pub(super) copies: Vec<TexelCopy>,
}

/// A recorder: the commands it took.
#[derive(Debug)]
pub struct Commands {
	pub(super) recorded: Recorded,
	pool:                Arc<Pool>,
}

impl Drop for Commands {
	fn drop(&mut self) {
		self.pool.recycle(std::mem::take(&mut self.recorded));
	}
}

impl backend::Commands<Direct3D11> for Commands {
	fn begin_pass(&mut self, desc: &PassDesc<'_, Direct3D11>) {
		let size = desc.color.0.size;
		let index = self.recorded.passes.len();
		self.recorded.passes.push(Begin {
			color: desc.color.clone(),
			resolve: desc.resolve.cloned(),
			depth: desc.depth.cloned(),
			clear: match desc.load {
				Load::Clear(color) => Some(color),
				Load::Load => None,
			},
			discard: desc.store == Store::Discard,
			size,
			area: desc.area.unwrap_or([0, 0, size[0], size[1]]),
			stamp: desc.stamp.map(|stamp| Stamp {
				watch: stamp.watch.clone(),
				lap:   stamp.lap,
				begin: stamp.begin,
				end:   stamp.end,
			}),
			label: if cfg!(debug_assertions) {
				desc.label.to_owned()
			} else {
				String::new()
			},
		});
		self.recorded.list.push(Command::Begin(index));
	}

	fn end_pass(&mut self) {
		self.recorded.list.push(Command::End);
	}

	fn viewport(&mut self, rect: Rect) {
		self.recorded.list.push(Command::Viewport(rect));
	}

	fn scissor(&mut self, rect: [u32; 4]) {
		self.recorded.list.push(Command::Scissor(rect));
	}

	fn pipeline(&mut self, pipeline: &Pipeline) {
		self.recorded.list.push(Command::Pipeline(pipeline.clone()));
	}

	fn bind(&mut self, group: u32, bindings: &Bindings, offsets: &[u32]) {
		let mut fixed = [0; MAX_DYNAMIC];
		for (slot, offset) in fixed.iter_mut().zip(offsets) {
			*slot = *offset;
		}
		self
			.recorded
			.list
			.push(Command::Bind { group, bindings: bindings.clone(), offsets: fixed });
	}

	fn vertices(&mut self, slot: u32, buffer: &Buffer, offset: u64) {
		self.recorded.list.push(Command::Vertices {
			slot,
			buffer: buffer.clone(),
			offset: offset as u32,
		});
	}

	fn indices(&mut self, buffer: &Buffer, offset: u64) {
		self
			.recorded
			.list
			.push(Command::Indices { buffer: buffer.clone(), offset: offset as u32 });
	}

	fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
		self
			.recorded
			.list
			.push(Command::Draw { vertices, instances });
	}

	fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
		self
			.recorded
			.list
			.push(Command::DrawIndexed { indices, base: base_vertex, instances });
	}

	fn copy(&mut self, copy: &TextureCopy<'_, Direct3D11>) {
		let index = self.recorded.copies.len();
		self.recorded.copies.push(TexelCopy::new(copy));
		self.recorded.list.push(Command::Copy(index));
	}
}
