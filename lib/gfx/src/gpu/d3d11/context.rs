//! The immediate context ([`Immediate`]) and the replay of recorded
//! commands on it.

use std::{
	collections::VecDeque,
	ffi::c_void,
	mem::MaybeUninit,
	ops::Range,
	sync::{Arc, atomic::Ordering},
	time::Duration,
};

use stencil_math::Rect;
use windows::{
	Win32::{
		Foundation::{E_FAIL, HANDLE, RECT},
		Graphics::{
			Direct3D11::{
				D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_VERTEX_BUFFER, D3D11_BOX, D3D11_BUFFER_DESC,
				D3D11_CLEAR_DEPTH, D3D11_CPU_ACCESS_WRITE, D3D11_FENCE_FLAG_NONE,
				D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_EVENT,
				D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DYNAMIC, D3D11_USAGE_IMMUTABLE, D3D11_VIEWPORT,
				ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device5, ID3D11DeviceContext1,
				ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Query,
				ID3D11ShaderResourceView, ID3DUserDefinedAnnotation,
			},
			Dxgi::{Common::DXGI_FORMAT_R32_UINT, DXGI_ERROR_DEVICE_REMOVED},
		},
	},
	core::{BOOL, Interface, PCWSTR},
};

use super::{
	commands::{Begin, Command, Commands, Stamp, TexelCopy},
	device::{Readback, Shared},
	hlsl::REGISTERS,
	pipeline::{IOTA_SLOT, Pipeline},
	resources::{Bindings, Bound, Buffer, Resource, Shadow},
	stopwatch::{self, Stamps},
};
use crate::gpu::types::{Error, MAX_DYNAMIC, MAX_GROUPS, MAX_VERTEX_BUFFERS};

/// Nothing, for every resource register of a stage.
static NO_VIEWS: [Option<ID3D11ShaderResourceView>; 128] = [const { None }; 128];

/// Submissions the GPU may be behind: the next waits until it ran the oldest
/// ([`Immediate::backlog`]). Presents are paced by the swapchain's frame
/// latency; this bounds the work submitted without one (passes submitted
/// ahead of a present, frames that wait for no drawable, a window whose
/// waitable stopped answering, and pressure drains of pending writes).
const BACKLOG: usize = 16;

/// A group's staged COM pointers, with one mask per shader stage. A slot
/// absent from a stage's mask must not be passed to D3D11 for that stage.
struct RegisterBatch<const N: usize> {
	values: [MaybeUninit<*mut c_void>; N],
	stages: [u128; 2],
}

impl<const N: usize> RegisterBatch<N> {
	const fn new() -> Self {
		Self { values: [MaybeUninit::uninit(); N], stages: [0; 2] }
	}

	fn set<T: Interface>(&mut self, register: usize, value: Option<&T>, bound: &Bound) {
		self.values[register].write(value.map_or(std::ptr::null_mut(), Interface::as_raw));
		let bit = 1_u128 << register;
		if bound.vertex {
			self.stages[0] |= bit;
		}
		if bound.fragment {
			self.stages[1] |= bit;
		}
	}

	fn runs(&self, stage: usize) -> impl Iterator<Item = Range<usize>> {
		runs(self.stages[stage])
	}

	fn ptr(&self, register: usize) -> *const *mut c_void {
		self.values[register..].as_ptr().cast()
	}
}

/// Contiguous runs of set bits, in register order.
fn runs(mut mask: u128) -> impl Iterator<Item = Range<usize>> {
	std::iter::from_fn(move || {
		if mask == 0 {
			return None;
		}
		let start = mask.trailing_zeros() as usize;
		let end = start + (mask >> start).trailing_ones() as usize;
		mask &= u128::MAX.unbounded_shl(end as u32);
		Some(start..end)
	})
}

/// The device's fence and submission sequence, used only under the context
/// lock.
#[derive(Debug)]
struct Fence {
	context: ID3D11DeviceContext4,
	raw:     ID3D11Fence,
	value:   u64,
}

impl Fence {
	fn new(shared: &Shared, context: &ID3D11DeviceContext1) -> Option<Self> {
		let device = shared.device.cast::<ID3D11Device5>().ok()?;
		let context = context.cast::<ID3D11DeviceContext4>().ok()?;
		let mut raw = None;
		// SAFETY: a private, initially unsignaled fence and a valid out slot.
		unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut raw) }.ok()?;
		Some(Self { context, raw: raw?, value: 0 })
	}
}

/// One fence value that can be waited for without the context lock.
pub(super) struct FencePoint {
	raw:   ID3D11Fence,
	value: u64,
}

impl FencePoint {
	/// Waits for this point on the GPU, without accessing the context.
	pub(super) fn wait(&self) -> windows::core::Result<()> {
		// SAFETY: the fence is live and Signal has queued this value.
		// A null event requests a synchronous wait.
		unsafe {
			self
				.raw
				.SetEventOnCompletion(self.value, HANDLE::default())?;
			match self.raw.GetCompletedValue() {
				u64::MAX => Err(windows::core::Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED)),
				value if value < self.value => Err(windows::core::Error::from_hresult(E_FAIL)),
				_ => Ok(()),
			}
		}
	}
}

/// The end of one submission's work, by which to tell the GPU ran it.
#[derive(Debug)]
enum Submitted {
	/// The fence value signaled after it.
	Fence(u64),
	/// An event query ended after it, on drivers without a fence.
	Query(ID3D11Query),
}

/// What a submission waits for first ([`Immediate::backlog`]).
pub(super) enum Backlog {
	/// Fewer than [`BACKLOG`] submissions are in flight.
	Clear,
	/// The oldest submission's fence point, to wait for without the lock.
	Fence(FencePoint),
	/// The oldest submission's event query, polled under the lock: try
	/// again a little later.
	Query,
}

/// The immediate context and what lives with it. Whatever touches the
/// context holds the device's one lock on this, without a timeout.
#[derive(Debug)]
pub(super) struct Immediate {
	pub context:         ID3D11DeviceContext1,
	/// Pass labels for GPU debuggers, in debug builds.
	annotation:          Option<ID3DUserDefinedAnnotation>,
	/// Shader and fixed-function state persists across passes.
	pipeline:            Option<Pipeline>,
	/// The buffer of 0, 1, 2, … at both of its slots ([`IOTA_SLOT`]).
	iota:                [Option<ID3D11Buffer>; 2],
	/// Its elements.
	iota_len:            u32,
	/// Per constant buffer register, where the driver lacks constant buffer
	/// offsetting: the buffer each bind copies its window into, and its
	/// size.
	scratch:             Vec<(Option<ID3D11Buffer>, u64)>,
	/// The reusable source buffer for partial constant-buffer uploads.
	pub constant_upload: Option<(ID3D11Buffer, u32)>,
	/// WARP's staging target for repeated synchronous reads.
	pub readback:        Option<Readback>,
	stamps:              Stamps,
	/// Uninitialized until the first submission or wait; `Some(None)` uses
	/// queries.
	#[expect(clippy::option_option, reason = "three states: not probed yet, queries, a fence")]
	fence:               Option<Option<Fence>>,
	/// The submissions the GPU may not have run yet, oldest first.
	submitted:           VecDeque<Submitted>,
	/// The full queue has already been flushed since its last append.
	backlog_flushed:     bool,
	/// Event queries of submissions the GPU ran, for reuse.
	free_events:         Vec<ID3D11Query>,
}

/// The bit of [`State::failed`] past every group's: the pipeline's shaders
/// could not be made.
const NO_SHADERS: u8 = 1 << MAX_GROUPS;

/// What a replay has set for the pass being replayed.
#[derive(Default)]
struct State<'a> {
	pass:     Option<&'a Begin>,
	pipeline: Option<&'a Pipeline>,
	/// The vertex buffer and offset of each slot.
	vertex:   [Option<(&'a Buffer, u32)>; MAX_VERTEX_BUFFERS],
	/// Slots to set again before the next draw.
	dirty:    u8,
	/// Groups whose latest bind failed to upload. Never draw with the
	/// previous contents of their registers, even on a later draw. With
	/// [`NO_SHADERS`], nor with the previous pipeline's shaders.
	failed:   u8,
	/// The index buffer.
	index:    Option<&'a Buffer>,
	/// Per stage (vertex, fragment): one past the last resource register
	/// set in the pass.
	views:    [u32; 2],
}

impl Immediate {
	/// The state of `context`.
	pub(super) fn new(context: ID3D11DeviceContext1) -> Self {
		let annotation = if cfg!(debug_assertions) {
			context.cast().ok()
		} else {
			None
		};
		// Our lock serializes the backend's calls; the runtime's own guards
		// those that DXGI and `DirectComposition` make on the context.
		if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
			// SAFETY: a plain flag of the context (`ID3D11Multithread`,
			// Windows 10 1607).
			let _ = unsafe { multithread.SetMultithreadProtected(true) };
		}
		Self {
			context,
			annotation,
			pipeline: None,
			iota: [None, None],
			iota_len: 0,
			scratch: vec![(None, 0); REGISTERS[0] as usize],
			constant_upload: None,
			readback: None,
			stamps: Stamps::default(),
			fence: None,
			submitted: VecDeque::with_capacity(BACKLOG + 1),
			backlog_flushed: false,
			free_events: Vec::new(),
		}
	}

	/// Clears the context for a back-buffer change and forgets cached state.
	pub(super) fn clear_state(&mut self) {
		// SAFETY: the caller holds the immediate-context lock.
		unsafe { self.context.ClearState() };
		self.pipeline = None;
	}

	/// Replays `commands`.
	pub(super) fn replay(&mut self, shared: &Shared, commands: &Commands) {
		self.bind_indices();
		let mut state = State::default();
		let recorded = &commands.recorded;
		for command in &recorded.list {
			match command {
				Command::Begin(index) => self.begin(shared, &recorded.passes[*index], &mut state),
				Command::End => self.end(shared, &mut state),
				Command::Viewport(rect) => self.viewport(*rect),
				Command::Scissor(rect) => self.scissor(*rect),
				Command::Pipeline(pipeline) => self.pipeline(shared, pipeline, &mut state),
				Command::Bind { group, bindings, offsets } => {
					let bit = 1_u8 << *group;
					match self.bind(shared, &mut state, *group, bindings, offsets) {
						Ok(()) => state.failed &= !bit,
						Err(error) => {
							state.failed |= bit;
							shared.raise("binding group upload", &error);
						},
					}
				},
				Command::Vertices { slot, buffer, offset } => {
					if let Some(vertex) = state.vertex.get_mut(*slot as usize) {
						*vertex = Some((buffer, *offset));
						state.dirty |= 1_u8 << *slot;
					}
				},
				Command::Indices { buffer, offset } => {
					state.index = Some(buffer);
					// SAFETY: a live index buffer of 32-bit indices.
					unsafe {
						self.context.IASetIndexBuffer(
							buffer.0.raw.as_ref(),
							DXGI_FORMAT_R32_UINT,
							*offset,
						);
					}
				},
				Command::Draw { vertices, instances } => {
					if !self.ready(shared, &mut state, u64::from(vertices.end), instances.end) {
						continue;
					}
					// SAFETY: the front draws only with complete state.
					unsafe {
						self.context.DrawInstanced(
							count(vertices),
							count(instances),
							vertices.start,
							instances.start,
						);
					}
				},
				Command::DrawIndexed { indices, base, instances } => {
					let largest = state
						.index
						.and_then(|index| index.0.max_index.as_ref())
						.map_or(0, |max| max.load(Ordering::Relaxed));
					let vertices = indexed_end(largest, *base);
					if !self.ready(shared, &mut state, vertices, instances.end) {
						continue;
					}
					// SAFETY: as for `Draw`, with an index buffer set.
					unsafe {
						self.context.DrawIndexedInstanced(
							count(indices),
							count(instances),
							indices.start,
							*base,
							instances.start,
						);
					}
				},
				Command::Copy(index) => self.copy(&recorded.copies[*index]),
			}
		}
	}

	/// Readies a draw that fetches vertices below `vertices` and instances
	/// below `instances`: the buffer of 0, 1, 2, … reaches as far as its
	/// pipeline reads it, and the vertex buffers are set. Skip draws whose
	/// bindings failed or whose index buffer cannot grow.
	fn ready(
		&mut self,
		shared: &Shared,
		state: &mut State<'_>,
		vertices: u64,
		instances: u32,
	) -> bool {
		let Some(pipeline) = state.pipeline else {
			return false;
		};
		if state.failed != 0 {
			return false;
		}
		let mut reach = if pipeline.0.vertex_index { vertices } else { 0 };
		if pipeline.0.instance_index {
			reach = reach.max(u64::from(instances));
		}
		if let Err(error) = self.grow_indices(shared, reach) {
			shared.faults.raise(error);
			return false;
		}
		self.vertex_buffers(state);
		true
	}

	/// Grows the buffer of 0, 1, 2, … to `len` elements at least, binding
	/// the new one at its slots: draws replayed before keep the old one.
	fn grow_indices(&mut self, shared: &Shared, len: u64) -> Result<(), Error> {
		if len <= u64::from(self.iota_len) {
			return Ok(());
		}
		let too_many =
			|| Error::OutOfMemory(stencil_i18n::tr!("error.vertex_indices", len = len.to_string()));
		let len = u32::try_from(len.next_power_of_two().max(1 << 16)).map_err(|_| too_many())?;
		let width = len.checked_mul(4).ok_or_else(too_many)?;
		let data: Vec<u32> = (0..len).collect();
		let desc = D3D11_BUFFER_DESC {
			ByteWidth:           width,
			Usage:               D3D11_USAGE_IMMUTABLE,
			BindFlags:           D3D11_BIND_VERTEX_BUFFER.0 as u32,
			CPUAccessFlags:      0,
			MiscFlags:           0,
			StructureByteStride: 0,
		};
		let init = D3D11_SUBRESOURCE_DATA {
			pSysMem:          data.as_ptr().cast(),
			SysMemPitch:      0,
			SysMemSlicePitch: 0,
		};
		let mut iota = None;
		// SAFETY: `data` holds `width` bytes, copied by the call.
		let result = unsafe {
			shared
				.device
				.CreateBuffer(&desc, Some(&init), Some(&mut iota))
		};
		let iota = shared.made("vertex index buffer", result, iota)?;
		self.iota = [Some(iota.clone()), Some(iota)];
		self.iota_len = len;
		self.bind_indices();
		Ok(())
	}

	/// Binds the buffer of 0, 1, 2, … at its slots, once it exists.
	fn bind_indices(&self) {
		if self.iota_len > 0 {
			let strides = [4_u32; 2];
			let offsets = [0_u32; 2];
			// SAFETY: two buffers, strides and offsets, as the count says.
			unsafe {
				self.context.IASetVertexBuffers(
					IOTA_SLOT,
					2,
					Some(self.iota.as_ptr()),
					Some(strides.as_ptr()),
					Some(offsets.as_ptr()),
				);
			}
		}
	}

	/// Begins `begin`'s pass: its attachments, cleared as asked, the
	/// viewport over all of them and the scissor over its area.
	fn begin<'a>(&mut self, shared: &Shared, begin: &'a Begin, state: &mut State<'a>) {
		*state = State { pass: Some(begin), ..State::default() };
		if let Some(stamp) = begin.stamp.as_ref().filter(|stamp| stamp.begin) {
			self.stamp(shared, stamp, false);
		}
		if let Some(annotation) = self.annotation.as_ref().filter(|_| !begin.label.is_empty()) {
			let label: Vec<u16> = begin.label.encode_utf16().chain([0]).collect();
			// SAFETY: a NUL-terminated label that outlives the call.
			unsafe { annotation.BeginEvent(PCWSTR(label.as_ptr())) };
		}
		let color = &begin.color.0;
		let depth = begin.depth.as_ref().and_then(|depth| depth.0.dsv.as_ref());
		// SAFETY: live views of the pass's attachments.
		unsafe {
			self
				.context
				.OMSetRenderTargets(Some(std::slice::from_ref(&color.rtv)), depth);
			if let (Some(clear), Some(rtv)) = (&begin.clear, &color.rtv) {
				self.context.ClearRenderTargetView(Some(rtv), &clear.0);
			}
			if let Some(dsv) = depth {
				self
					.context
					.ClearDepthStencilView(Some(dsv), D3D11_CLEAR_DEPTH.0, 1.0, 0);
			}
		}
		self.viewport(Rect { x: 0.0, y: 0.0, w: begin.size[0] as f32, h: begin.size[1] as f32 });
		self.scissor(begin.area);
	}

	/// Ends the pass: unbinds its attachments and the views it set, then
	/// resolves, discards and stamps as it was begun.
	fn end(&mut self, shared: &Shared, state: &mut State<'_>) {
		let Some(begin) = state.pass.take() else {
			return;
		};
		let color = &begin.color.0;
		// SAFETY: unbinding; then live textures of one size and format
		// (`resolve`), and live views (`DiscardView`).
		unsafe {
			self
				.context
				.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
			for (stage, &views) in state.views.iter().enumerate() {
				let none = Some(&NO_VIEWS[..views as usize]);
				match stage {
					0 if views > 0 => self.context.VSSetShaderResources(0, none),
					1 if views > 0 => self.context.PSSetShaderResources(0, none),
					_ => {},
				}
			}
			if let Some(resolve) = &begin.resolve {
				self
					.context
					.ResolveSubresource(&resolve.0.raw, 0, &color.raw, 0, color.format);
			}
			if begin.discard
				&& let Some(rtv) = &color.rtv
			{
				self.context.DiscardView(rtv);
			}
			if let Some(dsv) = begin.depth.as_ref().and_then(|depth| depth.0.dsv.as_ref()) {
				self.context.DiscardView(dsv);
			}
		}
		if let Some(stamp) = begin.stamp.as_ref().filter(|stamp| stamp.end) {
			self.stamp(shared, stamp, true);
		}
		if let Some(annotation) = self.annotation.as_ref().filter(|_| !begin.label.is_empty()) {
			// SAFETY: closes the event `begin` opened.
			unsafe { annotation.EndEvent() };
		}
		*state = State::default();
	}

	/// Writes `stamp`'s timestamp (its end when `end`).
	fn stamp(&mut self, shared: &Shared, stamp: &Stamp, end: bool) {
		let stamped = self
			.stamps
			.stamp(&shared.device, &self.context, &stamp.watch, stamp.lap, end);
		if let Err(error) = stamped {
			shared.raise("timestamp", &error);
		}
	}

	/// Maps clip space onto `rect`, depth 0 to 1.
	fn viewport(&self, rect: Rect) {
		let viewport = D3D11_VIEWPORT {
			TopLeftX: rect.x,
			TopLeftY: rect.y,
			Width:    rect.w,
			Height:   rect.h,
			MinDepth: 0.0,
			MaxDepth: 1.0,
		};
		// SAFETY: one viewport.
		unsafe { self.context.RSSetViewports(Some(&[viewport])) };
	}

	/// Limits draws to `rect`.
	fn scissor(&self, rect: [u32; 4]) {
		let rect = RECT {
			left:   rect[0] as i32,
			top:    rect[1] as i32,
			right:  (rect[0] + rect[2]) as i32,
			bottom: (rect[1] + rect[3]) as i32,
		};
		// SAFETY: one rectangle.
		unsafe { self.context.RSSetScissorRects(Some(&[rect])) };
	}

	/// Draws with `pipeline` from here on.
	fn pipeline<'a>(&mut self, shared: &Shared, pipeline: &'a Pipeline, state: &mut State<'a>) {
		let inner = &pipeline.0;
		if let Some(current) = state.pipeline {
			if Arc::ptr_eq(&current.0, inner) {
				return;
			}
			// A layout change makes the front rebind every required group.
			if state.failed != 0 && !Arc::ptr_eq(&current.0.layout.0, &inner.layout.0) {
				state.failed = 0;
			}
			for (slot, (old, new)) in current.0.strides.iter().zip(&inner.strides).enumerate() {
				if old != new {
					state.dirty |= 1 << slot;
				}
			}
		}
		state.pipeline = Some(pipeline);
		let (vertex, pixel) = match inner.shaders.get(shared) {
			Ok(shaders) => shaders,
			Err(error) => {
				state.failed |= NO_SHADERS;
				shared.faults.raise(error);
				return;
			},
		};
		state.failed &= !NO_SHADERS;
		let current = self.pipeline.as_ref().map(|pipeline| &pipeline.0);
		if current.is_some_and(|current| Arc::ptr_eq(current, inner)) {
			return;
		}
		fn changed<T: Interface>(current: Option<&T>, next: Option<&T>) -> bool {
			current.map(Interface::as_raw) != next.map(Interface::as_raw)
		}
		// SAFETY: live shader and state objects. Only this method sets them;
		// ClearState also clears our reference to the previous pipeline.
		unsafe {
			let bound = current.and_then(|p| p.shaders.made());
			if changed(bound.map(|(vertex, _)| vertex), Some(vertex)) {
				self.context.VSSetShader(Some(vertex), None);
			}
			if changed(bound.map(|(_, pixel)| pixel), Some(pixel)) {
				self.context.PSSetShader(Some(pixel), None);
			}
			if changed(current.and_then(|p| p.input.as_ref()), inner.input.as_ref()) {
				self.context.IASetInputLayout(inner.input.as_ref());
			}
			if current.is_none_or(|p| p.topology != inner.topology) {
				self.context.IASetPrimitiveTopology(inner.topology);
			}
			if changed(current.map(|p| &p.rasterizer), Some(&inner.rasterizer)) {
				self.context.RSSetState(Some(&inner.rasterizer));
			}
			if changed(current.map(|p| &p.blend), Some(&inner.blend)) {
				self
					.context
					.OMSetBlendState(Some(&inner.blend), None, u32::MAX);
			}
			if changed(current.map(|p| &p.depth), Some(&inner.depth)) {
				self.context.OMSetDepthStencilState(Some(&inner.depth), 0);
			}
		}
		self.pipeline = Some(pipeline.clone());
	}

	/// Sets the vertex buffers the slots changed to (or whose strides
	/// changed with the pipeline) since the last draw.
	fn vertex_buffers(&self, state: &mut State<'_>) {
		let Some(pipeline) = state.pipeline else {
			return;
		};
		let mut dirty = std::mem::take(&mut state.dirty);
		if dirty == 0 {
			return;
		}
		let mut buffers = [MaybeUninit::<*mut c_void>::uninit(); MAX_VERTEX_BUFFERS];
		let mut offsets = [MaybeUninit::<u32>::uninit(); MAX_VERTEX_BUFFERS];
		for slot in 0..MAX_VERTEX_BUFFERS {
			if dirty & (1 << slot) == 0 {
				continue;
			}
			if let Some((buffer, offset)) = state.vertex[slot] {
				buffers[slot].write(
					buffer
						.0
						.raw
						.as_ref()
						.map_or(std::ptr::null_mut(), Interface::as_raw),
				);
				offsets[slot].write(offset);
			} else {
				dirty &= !(1 << slot);
			}
		}
		let context = Interface::as_raw(&self.context);
		let vtable = Interface::vtable(&*self.context);
		for slots in runs(u128::from(dirty)) {
			let first = slots.start;
			// SAFETY: each set bit supplies one initialized buffer pointer,
			// stride and offset. The recorded buffers outlive the call.
			unsafe {
				(vtable.IASetVertexBuffers)(
					context,
					first as u32,
					slots.len() as u32,
					buffers[first..].as_ptr().cast(),
					pipeline.0.strides[first..].as_ptr(),
					offsets[first..].as_ptr().cast(),
				);
			}
		}
	}

	/// Binds group `group` at the registers the current pipeline's layout
	/// gives it.
	fn bind(
		&mut self,
		shared: &Shared,
		state: &mut State<'_>,
		group: u32,
		bindings: &Bindings,
		offsets: &[u32; MAX_DYNAMIC],
	) -> windows::core::Result<()> {
		let Some(pipeline) = state.pipeline else {
			return Ok(());
		};
		let Some(bases) = pipeline.0.layout.0.registers.bases.get(group as usize) else {
			return Ok(());
		};
		let mut views = RegisterBatch::<{ REGISTERS[1] as usize }>::new();
		let mut samplers = RegisterBatch::<{ REGISTERS[2] as usize }>::new();
		let mut constants = RegisterBatch::<{ REGISTERS[0] as usize }>::new();
		let mut first_constants = [0; REGISTERS[0] as usize];
		let mut counts = [0; REGISTERS[0] as usize];
		let mut dynamic = offsets.iter();
		for bound in bindings.0.iter() {
			// A stream written since it was last bound uploads here, ordered
			// after the draws replayed before (its writer never touches the
			// context).
			if let Some(upload) = &bound.upload {
				upload.flush(&self.context)?;
			}
			let register = (bases[bound.class as usize] + bound.local) as usize;
			match &bound.resource {
				Resource::Constant(window) => {
					let extra = if window.dynamic {
						dynamic.next().copied().unwrap_or(0)
					} else {
						0
					};
					let offset = window.offset + u64::from(extra);
					if shared.offsetting {
						first_constants[register] = (offset / 16) as u32;
						counts[register] = (window.size / 16) as u32;
						constants.set(register, window.buffer.as_ref(), bound);
					} else if let Some(shadow) = &window.shadow {
						self.copy_window(shared, register, shadow, offset, window.size)?;
						constants.set(register, self.scratch[register].0.as_ref(), bound);
					}
				},
				Resource::View(view) => views.set(register, view.as_ref(), bound),
				Resource::Sampler(sampler) => samplers.set(register, sampler.as_ref(), bound),
			}
		}

		let context = Interface::as_raw(&self.context);
		let vtable = Interface::vtable(&*self.context);
		let vtable1 = Interface::vtable(&self.context);
		for stage in 0..2 {
			let vertex = stage == 0;
			let set_views = if vertex {
				vtable.VSSetShaderResources
			} else {
				vtable.PSSetShaderResources
			};
			let set_samplers = if vertex {
				vtable.VSSetSamplers
			} else {
				vtable.PSSetSamplers
			};
			let set_constants = if vertex {
				vtable.VSSetConstantBuffers
			} else {
				vtable.PSSetConstantBuffers
			};
			let set_windows = if vertex {
				vtable1.VSSetConstantBuffers1
			} else {
				vtable1.PSSetConstantBuffers1
			};
			// SAFETY: each run only includes slots initialized for this stage.
			// Bindings and scratch own the COM objects until these calls return.
			unsafe {
				for slots in views.runs(stage) {
					set_views(context, slots.start as u32, slots.len() as u32, views.ptr(slots.start));
					state.views[stage] = state.views[stage].max(slots.end as u32);
				}
				for slots in samplers.runs(stage) {
					set_samplers(
						context,
						slots.start as u32,
						slots.len() as u32,
						samplers.ptr(slots.start),
					);
				}
				for slots in constants.runs(stage) {
					let start = slots.start;
					let count = slots.len() as u32;
					if shared.offsetting {
						set_windows(
							context,
							start as u32,
							count,
							constants.ptr(start),
							first_constants[start..].as_ptr(),
							counts[start..].as_ptr(),
						);
					} else {
						set_constants(context, start as u32, count, constants.ptr(start));
					}
				}
			}
		}
		Ok(())
	}

	/// Copies `size` bytes of `shadow` from `offset` into the scratch
	/// constant buffer of `register`, renamed by the map: draws before keep
	/// what it held.
	fn copy_window(
		&mut self,
		shared: &Shared,
		register: usize,
		shadow: &Shadow,
		offset: u64,
		size: u64,
	) -> windows::core::Result<()> {
		let scratch = &mut self.scratch[register];
		if scratch.0.is_none() || scratch.1 < size {
			let desc = D3D11_BUFFER_DESC {
				ByteWidth:           size as u32,
				Usage:               D3D11_USAGE_DYNAMIC,
				BindFlags:           D3D11_BIND_CONSTANT_BUFFER.0 as u32,
				CPUAccessFlags:      D3D11_CPU_ACCESS_WRITE.0 as u32,
				MiscFlags:           0,
				StructureByteStride: 0,
			};
			let mut buffer = None;
			// SAFETY: a complete description and a valid out slot.
			unsafe { shared.device.CreateBuffer(&desc, None, Some(&mut buffer)) }?;
			*scratch = (buffer, size);
		}
		let Some(buffer) = &scratch.0 else {
			return Err(windows::core::Error::from_hresult(E_FAIL));
		};
		let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
		// SAFETY: a dynamic buffer mapped for writing, renamed.
		unsafe {
			self
				.context
				.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
		}?;
		let shadow = shadow.lock();
		let start = (offset as usize).min(shadow.len());
		let end = (start + size as usize).min(shadow.len());
		// SAFETY: the mapping holds at least `size` bytes, and at most that
		// many are copied.
		unsafe {
			std::ptr::copy_nonoverlapping(
				shadow[start..end].as_ptr(),
				mapped.pData.cast::<u8>(),
				end - start,
			);
			self.context.Unmap(buffer, 0);
		}
		Ok(())
	}

	/// Copies texels between textures, layer by layer.
	fn copy(&self, copy: &TexelCopy) {
		let region = D3D11_BOX {
			left:   copy.src_at[0],
			top:    copy.src_at[1],
			front:  0,
			right:  copy.src_at[0] + copy.size[0],
			bottom: copy.src_at[1] + copy.size[1],
			back:   1,
		};
		for layer in 0..copy.layers {
			// SAFETY: live textures of one format, the region inside both
			// (the front checks it).
			unsafe {
				self.context.CopySubresourceRegion(
					&copy.dst.0.raw,
					copy.dst.subresource(0, copy.dst_layer + layer),
					copy.dst_at[0],
					copy.dst_at[1],
					0,
					&copy.src.0.raw,
					copy.src.subresource(0, layer),
					Some(&raw const region),
				);
			}
		}
	}

	/// Queues and flushes a fence point after work submitted so far.
	pub(super) fn signal_fence(
		&mut self,
		shared: &Shared,
	) -> windows::core::Result<Option<FencePoint>> {
		let Some(fence) = self
			.fence
			.get_or_insert_with(|| Fence::new(shared, &self.context))
		else {
			return Ok(None);
		};
		fence.value += 1;
		// SAFETY: this context and fence belong to the same device; the
		// caller holds the immediate-context lock.
		unsafe {
			fence.context.Signal(&fence.raw, fence.value)?;
			self.context.Flush();
		}
		Ok(Some(FencePoint { raw: fence.raw.clone(), value: fence.value }))
	}

	/// Uses queries for future waits after a fence call fails.
	pub(super) fn disable_fence(&mut self) {
		self.fence = Some(None);
	}

	/// Marks the end of the work replayed so far, which the caller's
	/// present or flush hands to the GPU, for [`Self::backlog`].
	pub(super) fn mark_submission(&mut self, shared: &Shared) {
		self.backlog_flushed = false;
		if let Some(fence) = self
			.fence
			.get_or_insert_with(|| Fence::new(shared, &self.context))
		{
			fence.value += 1;
			// SAFETY: this context and fence belong to the same device; the
			// caller holds the immediate-context lock.
			match unsafe { fence.context.Signal(&fence.raw, fence.value) } {
				Ok(()) => {
					self.submitted.push_back(Submitted::Fence(fence.value));
					return;
				},
				Err(error) => {
					tracing::debug!(%error, "D3D11 fence signal failed; using event queries");
					self.disable_fence();
				},
			}
		}
		match self.end_event(shared) {
			Ok(event) => self.submitted.push_back(Submitted::Query(event)),
			Err(error) => shared.raise("submission query", &error),
		}
	}

	/// Marks this prefix with an event that the caller owns until it
	/// signals. Other submissions and waits cannot overwrite it.
	fn end_event(&mut self, shared: &Shared) -> windows::core::Result<ID3D11Query> {
		let event = match self.free_events.pop() {
			Some(event) => event,
			None => stopwatch::query(&shared.device, D3D11_QUERY_EVENT)?,
		};
		// SAFETY: an event query not in flight on this context.
		unsafe { self.context.End(&event) };
		Ok(event)
	}

	/// Whether the GPU ran `submitted`, or can no longer tell (a lost
	/// device, a fence given up), which waits no longer.
	fn ran(&self, submitted: &Submitted) -> bool {
		match submitted {
			Submitted::Fence(value) => match &self.fence {
				// SAFETY: a live fence; a lost device completes every value
				// (`u64::MAX`).
				Some(Some(fence)) => (unsafe { fence.raw.GetCompletedValue() }) >= *value,
				_ => true,
			},
			Submitted::Query(event) => {
				!matches!(stopwatch::result::<BOOL>(&self.context, event), Ok(None))
			},
		}
	}

	/// The window can defer drawing before it maps streams or queues more
	/// work. Don't poll a fence or event on this path unless at the cap.
	pub(super) fn ready_for_frame(&mut self) -> bool {
		self.submitted.len() < BACKLOG || !self.backlog_full()
	}

	/// Retires completed submissions. An occluded present may not flush;
	/// make sure the oldest marker reaches the GPU, once per full queue,
	/// not on every refresh or event-query poll.
	fn backlog_full(&mut self) -> bool {
		while let Some(oldest) = self.submitted.front() {
			if !self.ran(oldest) {
				break;
			}
			if let Some(Submitted::Query(event)) = self.submitted.pop_front() {
				self.free_events.push(event);
			}
		}
		if self.submitted.len() < BACKLOG {
			return false;
		}
		if !self.backlog_flushed {
			// SAFETY: the caller holds the immediate-context lock.
			unsafe { self.context.Flush() };
			self.backlog_flushed = true;
		}
		true
	}

	/// What a submission must wait for, including non-window work and any
	/// submissions since the window checked [`Self::ready_for_frame`].
	pub(super) fn backlog(&mut self) -> Backlog {
		if !self.backlog_full() {
			return Backlog::Clear;
		}
		match (self.submitted.front(), &self.fence) {
			(Some(Submitted::Fence(value)), Some(Some(fence))) => {
				Backlog::Fence(FencePoint { raw: fence.raw.clone(), value: *value })
			},
			(Some(Submitted::Query(_)), _) => Backlog::Query,
			_ => Backlog::Clear,
		}
	}

	/// Closes the timestamp batch from this submission.
	pub(super) fn close_stamps(&mut self) {
		self.stamps.close(&self.context);
	}

	/// Reads timestamps ready now, without flushing pending work.
	pub(super) fn poll_stamps(&mut self, shared: &Shared) {
		if shared.gone() {
			self.stamps.fail();
		} else {
			self.stamps.poll(&self.context);
		}
	}

	/// Waits with an event query on drivers without a fence.
	pub(super) fn wait_query(mut guard: parking_lot::MutexGuard<'_, Self>, shared: &Shared) {
		let event = match guard.end_event(shared) {
			Ok(event) => event,
			Err(error) => {
				guard.stamps.fail();
				drop(guard);
				shared.wait_failed(&error);
				return;
			},
		};
		// SAFETY: flush once, under the context lock, so the marker reaches
		// the GPU even if the foreground has no more work.
		unsafe { guard.context.Flush() };
		loop {
			match stopwatch::result::<BOOL>(&guard.context, &event) {
				Ok(Some(_)) => {
					guard.free_events.push(event);
					guard.poll_stamps(shared);
					return;
				},
				Ok(None) => {
					parking_lot::MutexGuard::unlocked(&mut guard, || {
						std::thread::sleep(Duration::from_micros(250));
					});
					if shared.gone() {
						guard.stamps.fail();
						return;
					}
				},
				Err(error) => {
					guard.stamps.fail();
					drop(guard);
					shared.wait_failed(&error);
					return;
				},
			}
		}
	}
}

/// One past the largest vertex an indexed draw from `base` fetches, whose
/// index buffer holds no index above `largest`.
///
/// The largest index is the most any write put in the buffer (tracked as
/// it is written, `BufferInner::max_index`): an upper bound for any range
/// of it, so the buffer of 0, 1, 2, … covers every index a draw can read,
/// sparse high ones included, without reading the index buffer back.
fn indexed_end(largest: u32, base: i32) -> u64 {
	(i64::from(largest) + 1 + i64::from(base)).max(0) as u64
}

/// The length of `range`.
const fn count(range: &Range<u32>) -> u32 {
	range.end - range.start
}

#[cfg(test)]
mod tests {
	use super::{indexed_end, runs};

	#[test]
	fn binding_runs_keep_unset_registers_out_of_each_call() {
		let sparse = 0b11_0010 | (1_u128 << 127);
		assert!(runs(sparse).eq([1..2, 4..6, 127..128]));
		assert!(runs(u128::MAX).eq(std::iter::once(0..128)));
		assert!(runs(0).next().is_none());
	}

	#[test]
	fn indexed_draws_reach_past_their_largest_index_from_their_base() {
		assert_eq!(indexed_end(99, 0), 100);
		assert_eq!(indexed_end(99, 10), 110);
		// Sparse high indices count, not the index count.
		assert_eq!(indexed_end(1_000_000, 0), 1_000_001);
		// A negative base never reaches before the buffer.
		assert_eq!(indexed_end(3, -10), 0);
	}
}
