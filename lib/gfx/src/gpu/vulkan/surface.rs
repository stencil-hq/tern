//! Surfaces, swapchains and drawables.
//!
//! An image is acquired with a semaphore from the swapchain's pool, which
//! the frame's submission waits on; the submission signals the image's own
//! present semaphore, which the present waits on (one per image, so an
//! image acquired again finds its last present done with it). An image
//! acquired and never presented (a drawable dropped, or one acquired as
//! the swapchain went out of date) is handed out again by the next acquire
//! with its semaphore still pending. A swapchain destroys only semaphores
//! with nothing pending: one replaced or dropped hands the pending ones to
//! its lane ([`Core::consume`]), which submits a wait on them and destroys
//! them once it ran, unless the device is lost: then they are leaked, never
//! waited on.
//!
//! Android composites a swapchain whose transform differs from the
//! display's in an extra pass, and reports it suboptimal every frame. The
//! contract's drawables are in the window's orientation, so the swapchain
//! keeps the identity transform and such reports are expected, not
//! outdated (see the report's pre-rotation contract request).

use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};
#[cfg(target_os = "linux")]
use std::{task::Poll, time::Duration};

use ash::vk;
use parking_lot::Mutex;
#[cfg(target_os = "linux")]
use stencil_thread::{Qos, blocking};

use super::{Vulkan, conv, device::Core, instance::LOADER_RECORDS, resources::Texture};
use crate::gpu::{Acquired, Error, Pacing, SurfaceCaps, SurfaceConfig, SurfaceTarget, backend};

/// How long an acquire waits for an image at most: about a refresh, so a
/// window whose images the compositor holds back drops a frame instead of
/// stalling the thread every window draws on.
///
/// Android's buffer queue paces its one window by that wait: a dequeue
/// waits for the compositor to release an image, a refresh or more while
/// the GPU runs behind and far longer while an adaptive panel idles below
/// 60 Hz. A refresh's timeout there would drop those frames and, three in a
/// row, replace a swapchain that is only busy: it waits up to a second.
const ACQUIRE_TIMEOUT_NS: u64 = if cfg!(target_os = "android") {
	1_000_000_000
} else {
	16_000_000
};

/// Acquires in a row that time out before the swapchain is replaced: a
/// compositor that never releases its images (NVIDIA under `KWin`'s explicit
/// sync) would otherwise starve the window for good.
const TIMEOUTS_BEFORE_REPLACING: u8 = 3;

/// Keep ordinary resizes in step with the window manager, but do not wait
/// longer than a refresh for the driver's X11 round trips.
#[cfg(target_os = "linux")]
const REPLACEMENT_GRACE: Duration = Duration::from_millis(16);

/// A `VkSurfaceKHR`, destroyed after every swapchain of it.
pub struct SurfaceHandle {
	core:      Arc<Core>,
	raw:       vk::SurfaceKHR,
	/// Retained through `destroy_surface`, including when in-flight images
	/// keep a retired swapchain alive past the window's close.
	#[cfg(target_os = "linux")]
	commits:   Option<Arc<stencil_thread::CommitGate>>,
	/// Pins the X window until the driver no longer needs it.
	#[cfg(target_os = "linux")]
	xcb_owner: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl std::fmt::Debug for SurfaceHandle {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SurfaceHandle")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for SurfaceHandle {
	fn drop(&mut self) {
		if let Some(loader) = &self.core.instance.surface {
			// SAFETY: every swapchain of the surface held it and is gone.
			unsafe { loader.destroy_surface(self.raw, None) };
		}
	}
}

impl SurfaceHandle {
	/// The surface's current transform.
	fn transform(&self) -> Option<vk::SurfaceTransformFlagsKHR> {
		let loader = self.core.instance.surface.as_ref()?;
		// SAFETY: the surface and physical device are live.
		unsafe { loader.get_physical_device_surface_capabilities(self.core.physical, self.raw) }
			.ok()
			.map(|capabilities| capabilities.current_transform)
	}
}

/// A `VkSwapchainKHR`, destroyed after its images' views.
pub struct SwapHandle {
	core:    Arc<Core>,
	raw:     vk::SwapchainKHR,
	surface: Arc<SurfaceHandle>,
}

impl std::fmt::Debug for SwapHandle {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SwapHandle")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for SwapHandle {
	fn drop(&mut self) {
		if let Some(loader) = &self.core.swapchain {
			// SAFETY: every image view and submission of it is gone. The
			// owning Swapchain already waited out presents before destroying
			// their semaphores, or setup failed before any present was possible.
			// Waiting again here would drain unrelated work on the same queue.
			unsafe { loader.destroy_swapchain(self.raw, None) };
		}
	}
}

/// What acquiring and presenting share of a swapchain.
#[derive(Debug, Default)]
struct SwapState {
	/// Acquire semaphores with nothing pending, free for the next acquire.
	/// Every other one is in `held`, a [`Drawable`] or a submission.
	free:             Vec<vk::Semaphore>,
	/// Images acquired and not presented, with their pending semaphores.
	held:             Vec<(u32, vk::Semaphore)>,
	/// The swapchain no longer matches its window.
	outdated:         bool,
	/// The system took the surface away.
	lost:             bool,
	/// The display's transform differs from the swapchain's: suboptimal
	/// reports are expected.
	rotated:          bool,
	/// The driver called the swapchain suboptimal: it is replaced at the
	/// next acquire, once the image at hand is shown.
	suboptimal:       bool,
	/// It replaced a swapchain the driver called suboptimal: when it is
	/// called so too, it stays.
	after_suboptimal: bool,
	/// Acquires in a row that got no image in time.
	timeouts:         u8,
}

impl SwapState {
	/// The driver called the swapchain suboptimal (an acquire or a present
	/// did, the window's transform aside). The image it gave still shows:
	/// Vulkan counts a suboptimal acquire a success, and some window
	/// systems call every swapchain suboptimal (Mesa's Wayland swapchains
	/// while the compositor's preferred buffer modifiers are out of reach,
	/// Xwayland's while it copies), where waiting for an optimal one would
	/// show nothing. One replacement is tried; a replacement called
	/// suboptimal in turn is kept.
	const fn suboptimal(&mut self) {
		if !self.after_suboptimal {
			self.suboptimal = true;
			self.outdated = true;
		}
	}
}

/// A configured swapchain: its images and semaphores.
pub struct Swapchain {
	core:       Arc<Core>,
	handle:     Arc<SwapHandle>,
	images:     Vec<Texture>,
	/// Per image: the semaphore its present waits on.
	present:    Vec<vk::Semaphore>,
	/// Per image: no pass used it yet, so it is in `UNDEFINED`.
	fresh:      Vec<AtomicBool>,
	/// The transform the swapchain was made with.
	transform:  vk::SurfaceTransformFlagsKHR,
	/// A Wayland swapchain belongs to exactly one mapping of its window.
	#[cfg(target_os = "linux")]
	generation: u64,
	state:      Mutex<SwapState>,
}

impl std::fmt::Debug for Swapchain {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Swapchain")
			.field("images", &self.images.len())
			.finish_non_exhaustive()
	}
}

impl Drop for Swapchain {
	fn drop(&mut self) {
		self.core.queue_idle();
		let state = self.state.get_mut();
		// A drawable that outlived its surface gave its semaphore back after
		// the swapchain was retired.
		self
			.core
			.orphan(state.held.drain(..).map(|(_, semaphore)| semaphore));
		// SAFETY: a free semaphore has nothing pending; every submission that
		// signaled a present semaphore ran (each held the swapchain), and the
		// queue is idle.
		unsafe {
			for &semaphore in state.free.iter().chain(&self.present) {
				self.core.raw.destroy_semaphore(semaphore, None);
			}
		}
	}
}

impl Swapchain {
	/// Marks the swapchain outdated so the next acquire replaces it.
	pub fn invalidate(&self) {
		self.state.lock().outdated = true;
	}

	/// Takes back an acquire semaphore whose wait ran.
	pub fn release(&self, semaphore: vk::Semaphore) {
		self.state.lock().free.push(semaphore);
	}

	/// Whether no submission the queue accepted used image `index` yet: it
	/// is still in `UNDEFINED`.
	pub fn fresh(&self, index: u32) -> bool {
		self
			.fresh
			.get(index as usize)
			.is_some_and(|fresh| fresh.load(Ordering::Acquire))
	}

	/// Notes that the queue accepted a submission that leaves image `index`
	/// presentable.
	pub fn used(&self, index: u32) {
		if let Some(fresh) = self.fresh.get(index as usize) {
			fresh.store(false, Ordering::Release);
		}
	}

	/// The semaphore image `index`'s present waits on.
	pub fn present_semaphore(&self, index: u32) -> vk::Semaphore {
		self.present[index as usize]
	}

	/// Whether a suboptimal report only means the display turned: the
	/// swapchain is as large as before, rotated by the compositor.
	fn turned(&self, state: &mut SwapState) -> bool {
		// X11 window geometry already reflects the server's display rotation.
		// A second capability query here would wait for X11 on acquire.
		#[cfg(target_os = "linux")]
		if self.handle.surface.xcb_owner.is_some() {
			return false;
		}
		if !state.rotated {
			state.rotated = self
				.handle
				.surface
				.transform()
				.is_some_and(|current| current != self.transform);
		}
		state.rotated
	}

	/// Presents image `index` on `queue` (held by the caller).
	pub fn present(&self, core: &Core, queue: vk::Queue, index: u32) {
		let Some(loader) = &core.swapchain else {
			return;
		};
		let waits = [self.present[index as usize]];
		let swapchains = [self.handle.raw];
		let indices = [index];
		let info = vk::PresentInfoKHR::default()
			.wait_semaphores(&waits)
			.swapchains(&swapchains)
			.image_indices(&indices);
		let present = || {
			#[cfg(target_os = "linux")]
			let _presenting = crate::gpu::presenting();
			// SAFETY: the image was acquired and its present semaphore is
			// signaled by the submission just made; the queue is the caller's.
			// On Wayland the gate owns the surface through the entire call.
			unsafe { loader.queue_present(queue, &info) }
		};
		#[cfg(target_os = "linux")]
		let presented = if let Some(commits) = &self.handle.surface.commits {
			let Some(result) = commits.present_buffer(self.generation, present) else {
				// Unmapped since acquire. Submission already signals this
				// image's semaphore: retire the swapchain, never re-signal it.
				// As on an out-of-date present the flight pins it until done.
				self.state.lock().outdated = true;
				return;
			};
			result
		} else {
			present()
		};
		#[cfg(not(target_os = "linux"))]
		let presented = present();
		let mut state = self.state.lock();
		match presented {
			Ok(false) => {},
			Ok(true) => {
				if !self.turned(&mut state) {
					state.suboptimal();
				}
			},
			Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => state.outdated = true,
			Err(vk::Result::ERROR_SURFACE_LOST_KHR) => state.lost = true,
			Err(e) => {
				drop(state);
				core.faults.raise(core.error("presenting", e));
			},
		}
	}

	/// The pending semaphores of images acquired and never presented, for
	/// [`Core::consume`] to wait on.
	pub fn take_held(&self) -> Vec<vk::Semaphore> {
		self
			.state
			.lock()
			.held
			.drain(..)
			.map(|(_, semaphore)| semaphore)
			.collect()
	}
}

/// What a submission takes of a drawable to present it.
pub struct Presented {
	/// The swapchain.
	pub swapchain: Arc<Swapchain>,
	/// The image's index.
	pub index:     u32,
	/// The semaphore its acquire signals.
	pub acquire:   vk::Semaphore,
	/// The image.
	pub texture:   Texture,
}

/// One frame of a surface.
pub struct Drawable {
	texture: Texture,
	/// The swapchain, image index and acquire semaphore; taken by the
	/// submission that presents it.
	image:   Option<(Arc<Swapchain>, u32, vk::Semaphore)>,
}

impl std::fmt::Debug for Drawable {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Drawable")
			.field("texture", &self.texture)
			.finish_non_exhaustive()
	}
}

impl Drop for Drawable {
	fn drop(&mut self) {
		// Unpresented, the image goes back to its swapchain for the next
		// acquire, its semaphore still pending.
		if let Some((swapchain, index, semaphore)) = self.image.take() {
			swapchain.state.lock().held.push((index, semaphore));
		}
	}
}

impl Drawable {
	/// The swapchain, image index and acquire semaphore, while the drawable
	/// still owns them (a drop gives them back to the swapchain).
	pub fn image(&self) -> Option<(&Arc<Swapchain>, u32, vk::Semaphore)> {
		self
			.image
			.as_ref()
			.map(|(swapchain, index, acquire)| (swapchain, *index, *acquire))
	}

	/// The swapchain image.
	pub fn raw_image(&self) -> vk::Image {
		self.texture.0.image
	}

	/// The parts a submission presents, which the drawable no longer gives
	/// back as it drops: taken only once the queue accepted the submission
	/// that waits on its acquire semaphore.
	pub fn into_parts(mut self) -> Option<Presented> {
		let (swapchain, index, acquire) = self.image.take()?;
		Some(Presented { swapchain, index, acquire, texture: self.texture.clone() })
	}
}

impl backend::Drawable<Vulkan> for Drawable {
	fn texture(&self) -> Texture {
		self.texture.clone()
	}
}

/// A window's presentation target.
pub struct Surface {
	handle:      Arc<SurfaceHandle>,
	swapchains:  Swapchains,
	#[cfg(target_os = "linux")]
	replacement: Option<Replacement>,
	/// Launch checks the first configuration synchronously to select a device.
	#[cfg(target_os = "linux")]
	initialized: bool,
	/// A newer configuration arrived while the replacement was in flight, or
	/// the replacement failed. The next acquire asks to configure again.
	#[cfg(target_os = "linux")]
	stale:       bool,
}

#[derive(Default)]
struct Swapchains {
	current: Option<Arc<Swapchain>>,
	/// A minimized Win32 window's extent is 0 by 0: a swapchain cannot exist
	/// until it has an area again.
	hidden:  bool,
}

#[cfg(target_os = "linux")]
struct Replacement {
	config: SurfaceConfig,
	result: flume::Receiver<(Swapchains, Result<(), Error>)>,
}

impl std::fmt::Debug for Surface {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Surface")
			.field("handle", &self.handle)
			.finish_non_exhaustive()
	}
}

impl Drop for Swapchains {
	fn drop(&mut self) {
		if let Some(swapchain) = self.current.take() {
			swapchain.core.consume(&swapchain);
		}
	}
}

#[cfg(target_os = "linux")]
impl Drop for Surface {
	fn drop(&mut self) {
		if self.handle.xcb_owner.is_some()
			&& (self.replacement.is_some() || self.swapchains.current.is_some())
		{
			let replacement = self.replacement.take();
			let swapchains = std::mem::take(&mut self.swapchains);
			// A result already in the channel can own a swapchain, too.
			if let Err(error) =
				blocking::run(Qos::Interactive, move || drop((replacement, swapchains)))
			{
				tracing::warn!(%error, "could not retire the X11 swapchain off the window thread");
			}
		}
	}
}

/// A surface presenting to `target`.
///
/// # Safety
/// `target` names a live native object that outlives the surface.
pub unsafe fn surface(core: &Arc<Core>, target: SurfaceTarget) -> Result<Surface, Error> {
	let instance = &core.instance;
	let unsupported = || {
		Error::CreateSurface(
			stencil_i18n::tr!("error.the_vulkan_driver_has_no_surface_for_it").into_owned(),
		)
	};
	#[cfg(target_os = "linux")]
	let mut commits = None;
	#[cfg(target_os = "linux")]
	let mut xcb_owner = None;
	let raw = match target {
		#[cfg(target_os = "linux")]
		SurfaceTarget::Wayland { display, surface, commits: gate } => {
			commits = Some(gate);
			let loader = instance.wayland.as_ref().ok_or_else(unsupported)?;
			let info = vk::WaylandSurfaceCreateInfoKHR::default()
				.display(display.as_ptr())
				.surface(surface.as_ptr());
			// SAFETY: the caller keeps the display and surface alive.
			unsafe { loader.create_wayland_surface(&info, None) }
		},
		#[cfg(target_os = "linux")]
		SurfaceTarget::Xcb { connection, window, owner, .. } => {
			xcb_owner = Some(owner);
			let loader = instance.xcb.as_ref().ok_or_else(unsupported)?;
			let info = vk::XcbSurfaceCreateInfoKHR::default()
				.connection(connection.as_ptr())
				.window(window.get());
			// SAFETY: the caller keeps the connection live, the owner the window.
			unsafe { loader.create_xcb_surface(&info, None) }
		},
		#[cfg(target_os = "android")]
		SurfaceTarget::Window(window) => {
			let loader = instance.android.as_ref().ok_or_else(unsupported)?;
			let info = vk::AndroidSurfaceCreateInfoKHR::default().window(window.as_ptr());
			// SAFETY: the caller keeps the window alive.
			unsafe { loader.create_android_surface(&info, None) }
		},
		#[cfg(windows)]
		SurfaceTarget::Hwnd(hwnd) => {
			use windows::{Win32::System::LibraryLoader::GetModuleHandleW, core::PCWSTR};
			let loader = instance.win32.as_ref().ok_or_else(unsupported)?;
			// SAFETY: a null name asks for the process's own module, which
			// lives as long as the process.
			let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|e| {
				Error::CreateSurface(stencil_i18n::tr!("error.getmodulehandlew", e = e.to_string()))
			})?;
			let info = vk::Win32SurfaceCreateInfoKHR::default()
				.hinstance(module.0 as vk::HINSTANCE)
				.hwnd(hwnd.get());
			// SAFETY: the caller keeps the window alive.
			unsafe { loader.create_win32_surface(&info, None) }
		},
	}
	.map_err(|e| {
		Error::CreateSurface(stencil_i18n::tr!("error.vkcreate_surfacekhr", e = e.to_string()))
	})?;
	let handle = Arc::new(SurfaceHandle {
		core: Arc::clone(core),
		raw,
		#[cfg(target_os = "linux")]
		commits,
		#[cfg(target_os = "linux")]
		xcb_owner,
	});
	let loader = instance.surface.as_ref().ok_or_else(unsupported)?;
	// SAFETY: the surface and physical device are live.
	let supported =
		unsafe { loader.get_physical_device_surface_support(core.physical, core.family, raw) };
	if !matches!(supported, Ok(true)) || core.swapchain.is_none() {
		return Err(Error::CreateSurface(
			stencil_i18n::tr!("error.the_device_s_queue_cannot_present_to_it").into_owned(),
		));
	}
	Ok(Surface {
		handle,
		swapchains: Swapchains::default(),
		#[cfg(target_os = "linux")]
		replacement: None,
		#[cfg(target_os = "linux")]
		initialized: false,
		#[cfg(target_os = "linux")]
		stale: false,
	})
}

/// The contract's pacing of a present mode.
const fn pacing(mode: vk::PresentModeKHR) -> Option<Pacing> {
	match mode {
		vk::PresentModeKHR::FIFO => Some(Pacing::Fifo),
		vk::PresentModeKHR::MAILBOX => Some(Pacing::Mailbox),
		vk::PresentModeKHR::IMMEDIATE => Some(Pacing::Immediate),
		_ => None,
	}
}

/// The swapchain image count for `latency` frames waiting to be shown in
/// present `mode`, within the surface's `min` and `max` (0: no maximum).
/// Mailbox takes one more: the compositor holds the image on screen and the
/// one queued to replace it, and with only those two nothing is left to
/// draw into, nor anything newer to release them for.
pub fn image_count(latency: u32, mode: vk::PresentModeKHR, min: u32, max: u32) -> u32 {
	let spare = u32::from(mode == vk::PresentModeKHR::MAILBOX);
	let count = (latency + 1 + spare).max(min);
	if max == 0 { count } else { count.min(max) }
}

/// The composite alpha mode for an `opaque` swapchain (else premultiplied)
/// among `supported`.
pub fn composite_alpha(
	opaque: bool,
	supported: vk::CompositeAlphaFlagsKHR,
) -> vk::CompositeAlphaFlagsKHR {
	use vk::CompositeAlphaFlagsKHR as A;
	let order = if opaque {
		[A::OPAQUE, A::INHERIT, A::PRE_MULTIPLIED, A::POST_MULTIPLIED]
	} else {
		[A::PRE_MULTIPLIED, A::INHERIT, A::OPAQUE, A::POST_MULTIPLIED]
	};
	order
		.into_iter()
		.find(|&mode| supported.contains(mode))
		.unwrap_or(A::OPAQUE)
}

/// Whether a surface whose largest extent is `max` shows nowhere: a
/// minimized Win32 window's is 0 by 0, and no swapchain can have it.
pub const fn hidden(max: vk::Extent2D) -> bool {
	max.width == 0 || max.height == 0
}

impl Surface {
	/// Reclaims the swapchains once the driver finishes replacing them.
	#[cfg(target_os = "linux")]
	fn collect_replacement(&mut self, wait: Duration) -> Poll<Result<(), Error>> {
		let Some(replacement) = &self.replacement else {
			return Poll::Ready(Ok(()));
		};
		let result = match replacement.result.recv_timeout(wait) {
			Ok((swapchains, result)) => {
				self.swapchains = swapchains;
				result
			},
			Err(flume::RecvTimeoutError::Timeout) => return Poll::Pending,
			Err(flume::RecvTimeoutError::Disconnected) => {
				Err(Error::Gpu("X11 swapchain worker stopped".into()))
			},
		};
		self.replacement = None;
		self.stale |= result.is_err();
		Poll::Ready(result)
	}

	/// Gives the driver ownership of the old swapchain while it queries X11
	/// and replaces it. No acquire can use it in the meantime.
	#[cfg(target_os = "linux")]
	fn replace_xcb(&mut self, config: SurfaceConfig) -> Result<(), Error> {
		let (done, result) = flume::bounded(1);
		let handle = Arc::clone(&self.handle);
		let mut swapchains = std::mem::take(&mut self.swapchains);
		blocking::run(Qos::Interactive, move || {
			let result = swapchains.configure(&handle, &config);
			let _ = done.send((swapchains, result));
		})
		.map_err(|error| Error::Gpu(format!("starting an X11 swapchain replacement: {error}")))?;
		self.replacement = Some(Replacement { config, result });
		self.stale = false;
		match self.collect_replacement(REPLACEMENT_GRACE) {
			Poll::Ready(result) => result,
			Poll::Pending => Ok(()),
		}
	}

	/// The largest swapchain extent the surface takes now.
	fn area(&self) -> Option<vk::Extent2D> {
		let core = &self.handle.core;
		let surfaces = core.instance.surface.as_ref()?;
		let (physical, raw) = (core.physical, self.handle.raw);
		// SAFETY: the surface and physical device are live.
		unsafe { surfaces.get_physical_device_surface_capabilities(physical, raw) }
			.ok()
			.map(|capabilities| capabilities.max_image_extent)
	}

	/// A semaphore for an acquire.
	fn semaphore(&self, state: &mut SwapState) -> Result<vk::Semaphore, vk::Result> {
		if let Some(semaphore) = state.free.pop() {
			return Ok(semaphore);
		}
		// SAFETY: the device is live.
		unsafe {
			self
				.handle
				.core
				.raw
				.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
		}
	}

	/// The drawable of `swapchain`'s image `index`.
	fn drawable(swapchain: &Arc<Swapchain>, index: u32, semaphore: vk::Semaphore) -> Drawable {
		Drawable {
			texture: swapchain.images[index as usize].clone(),
			image:   Some((Arc::clone(swapchain), index, semaphore)),
		}
	}
}

impl backend::Surface<Vulkan> for Surface {
	fn caps(&self) -> SurfaceCaps {
		let empty = SurfaceCaps {
			formats:     Vec::new(),
			pacings:     vec![Pacing::Fifo],
			translucent: false,
		};
		let core = &self.handle.core;
		let Some(loader) = &core.instance.surface else {
			return empty;
		};
		let (physical, raw) = (core.physical, self.handle.raw);
		// SAFETY: the surface and physical device are live.
		let (formats, modes, capabilities) = unsafe {
			(
				loader.get_physical_device_surface_formats(physical, raw),
				loader.get_physical_device_surface_present_modes(physical, raw),
				loader.get_physical_device_surface_capabilities(physical, raw),
			)
		};
		let mut caps = empty;
		for format in formats.unwrap_or_default() {
			if format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
				&& let Some(format) = conv::surface_format(format.format)
				&& !caps.formats.contains(&format)
			{
				caps.formats.push(format);
			}
		}
		for mode in modes.unwrap_or_default() {
			if let Some(pacing) = pacing(mode)
				&& !caps.pacings.contains(&pacing)
			{
				caps.pacings.push(pacing);
			}
		}
		// Windows' drivers present through the window's redirection surface,
		// which DWM composites opaque, and offer only opaque swapchains
		// there as a rule; the host made the window opaque anyway
		// (`translucent_windows`), so no driver's claim is taken.
		caps.translucent = !cfg!(windows)
			&& capabilities.is_ok_and(|capabilities| {
				capabilities
					.supported_composite_alpha
					.contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED)
			});
		caps
	}

	fn configure(&mut self, config: &SurfaceConfig) -> Result<(), Error> {
		#[cfg(target_os = "linux")]
		if self.initialized && self.handle.xcb_owner.is_some() {
			if let Some(replacement) = &self.replacement {
				if replacement.config == *config {
					self.stale = false;
					return match self.collect_replacement(Duration::ZERO) {
						Poll::Ready(result) => result,
						Poll::Pending => Ok(()),
					};
				}
				match self.collect_replacement(Duration::ZERO) {
					Poll::Pending => {
						self.stale = true;
						return Ok(());
					},
					Poll::Ready(Err(error)) => self.handle.core.faults.raise(error),
					Poll::Ready(Ok(())) => {},
				}
			}
			return self.replace_xcb(*config);
		}
		self.swapchains.configure(&self.handle, config)?;
		#[cfg(target_os = "linux")]
		{
			self.initialized = self.swapchains.current.is_some();
		}
		Ok(())
	}

	#[cfg(target_os = "linux")]
	fn buffer_free(&self) -> bool {
		self.replacement.as_ref().is_none_or(|replacement| {
			!replacement.result.is_empty() || replacement.result.is_disconnected()
		})
	}

	fn acquire(&mut self) -> Acquired<Drawable> {
		#[cfg(target_os = "linux")]
		{
			match self.collect_replacement(Duration::ZERO) {
				Poll::Pending => return Acquired::Timeout,
				Poll::Ready(Err(error)) => {
					self.handle.core.faults.raise(error);
					return Acquired::Timeout;
				},
				Poll::Ready(Ok(())) => {},
			}
			if self.stale || (self.swapchains.hidden && self.handle.xcb_owner.is_some()) {
				return Acquired::Outdated;
			}
		}
		self.acquire_drawable()
	}
}

impl Swapchains {
	fn configure(
		&mut self,
		handle: &Arc<SurfaceHandle>,
		config: &SurfaceConfig,
	) -> Result<(), Error> {
		let core = &handle.core;
		if core.lost() {
			return Err(Core::gone("configure"));
		}
		let (Some(surfaces), Some(swapchains)) = (&core.instance.surface, &core.swapchain) else {
			return Err(Error::Gpu(
				stencil_i18n::tr!("error.the_device_does_not_present").into_owned(),
			));
		};
		// SAFETY: the surface and physical device are live.
		let capabilities =
			unsafe { surfaces.get_physical_device_surface_capabilities(core.physical, handle.raw) }
				.map_err(|e| core.error("surface capabilities", e))?;
		let format = conv::format(config.format, vk::Format::UNDEFINED);
		let mode = match config.pacing {
			Pacing::Fifo => vk::PresentModeKHR::FIFO,
			Pacing::Mailbox => vk::PresentModeKHR::MAILBOX,
			Pacing::Immediate => vk::PresentModeKHR::IMMEDIATE,
		};
		let (min, max) = (capabilities.min_image_extent, capabilities.max_image_extent);
		if hidden(max) {
			// The window shows nowhere: acquires answer `Occluded` until it
			// has an area again, then `Outdated` so it is configured anew.
			if let Some(old) = self.current.take() {
				core.consume(&old);
			}
			self.hidden = true;
			return Ok(());
		}
		self.hidden = false;
		let extent = vk::Extent2D {
			width:  config.size[0].clamp(min.width, max.width.max(min.width)),
			height: config.size[1].clamp(min.height, max.height.max(min.height)),
		};
		let transform = if capabilities
			.supported_transforms
			.contains(vk::SurfaceTransformFlagsKHR::IDENTITY)
		{
			vk::SurfaceTransformFlagsKHR::IDENTITY
		} else {
			capabilities.current_transform
		};
		let old = self.current.take();
		let after_suboptimal = old.as_ref().is_some_and(|old| old.state.lock().suboptimal);
		let info = vk::SwapchainCreateInfoKHR::default()
			.surface(handle.raw)
			.min_image_count(image_count(
				config.latency,
				mode,
				capabilities.min_image_count,
				capabilities.max_image_count,
			))
			.image_format(format)
			.image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
			.image_extent(extent)
			.image_array_layers(1)
			.image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
			.image_sharing_mode(vk::SharingMode::EXCLUSIVE)
			.pre_transform(transform)
			.composite_alpha(composite_alpha(config.opaque, capabilities.supported_composite_alpha))
			.present_mode(mode)
			.clipped(true)
			.old_swapchain(
				old.as_ref()
					.map_or(vk::SwapchainKHR::null(), |old| old.handle.raw),
			);
		let created = {
			// The loader looks the device's record up to create a swapchain.
			let _records = LOADER_RECORDS.read();
			// SAFETY: `info` names a live surface and, when replacing, its last
			// swapchain, of which no drawable is out.
			unsafe { swapchains.create_swapchain(&info, None) }
		};
		// The old swapchain is retired either way.
		if let Some(old) = old {
			core.consume(&old);
		}
		let raw = created.map_err(|e| core.error("creating a swapchain", e))?;
		let swap = Arc::new(SwapHandle { core: Arc::clone(core), raw, surface: Arc::clone(handle) });
		// SAFETY: the swapchain is live.
		let images = unsafe { swapchains.get_swapchain_images(raw) }
			.map_err(|e| core.error("swapchain images", e))?;
		let size = [extent.width, extent.height];
		let mut textures = Vec::with_capacity(images.len());
		let mut present = Vec::with_capacity(images.len());
		for &image in &images {
			textures.push(Texture::swapchain(core, &swap, image, format, size)?);
			// SAFETY: the device is live.
			match unsafe {
				core
					.raw
					.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
			} {
				Ok(semaphore) => present.push(semaphore),
				Err(e) => {
					for semaphore in present {
						// SAFETY: nothing used the semaphore.
						unsafe { core.raw.destroy_semaphore(semaphore, None) };
					}
					return Err(core.error("creating a semaphore", e));
				},
			}
		}
		let state = SwapState {
			rotated: capabilities.current_transform != transform,
			after_suboptimal,
			..SwapState::default()
		};
		self.current = Some(Arc::new(Swapchain {
			core: Arc::clone(core),
			handle: swap,
			fresh: images.iter().map(|_| AtomicBool::new(true)).collect(),
			images: textures,
			present,
			transform,
			#[cfg(target_os = "linux")]
			generation: handle.commits.as_ref().map_or(0, |gate| gate.generation()),
			state: Mutex::new(state),
		}));
		Ok(())
	}
}

impl Surface {
	fn acquire_drawable(&self) -> Acquired<Drawable> {
		if self.swapchains.hidden {
			return if self.area().is_some_and(hidden) {
				Acquired::Occluded
			} else {
				Acquired::Outdated
			};
		}
		let Some(swapchain) = self.swapchains.current.clone() else {
			return Acquired::Outdated;
		};
		#[cfg(target_os = "linux")]
		if let Some(commits) = &self.handle.commits {
			let Some(generation) = commits.acquire() else {
				return Acquired::Occluded;
			};
			if generation != swapchain.generation {
				return Acquired::Outdated;
			}
		}
		let core = &self.handle.core;
		let Some(loader) = &core.swapchain else {
			return Acquired::Lost;
		};
		if core.lost() {
			return Acquired::Lost;
		}
		let mut state = swapchain.state.lock();
		if state.lost {
			return Acquired::Lost;
		}
		if state.outdated {
			return Acquired::Outdated;
		}
		if let Some((index, semaphore)) = state.held.pop() {
			return Acquired::Ready(Self::drawable(&swapchain, index, semaphore));
		}
		let semaphore = match self.semaphore(&mut state) {
			Ok(semaphore) => semaphore,
			Err(e) => {
				drop(state);
				core.faults.raise(core.error("creating a semaphore", e));
				return Acquired::Timeout;
			},
		};
		// SAFETY: the swapchain is live, the semaphore unsignaled with nothing
		// pending; the state lock keeps acquires of the swapchain apart.
		let acquired = unsafe {
			loader.acquire_next_image(
				swapchain.handle.raw,
				ACQUIRE_TIMEOUT_NS,
				semaphore,
				vk::Fence::null(),
			)
		};
		match acquired {
			Ok((index, false)) => {
				state.timeouts = 0;
				drop(state);
				Acquired::Ready(Self::drawable(&swapchain, index, semaphore))
			},
			Ok((index, true)) => {
				state.timeouts = 0;
				if !swapchain.turned(&mut state) {
					state.suboptimal();
				}
				drop(state);
				Acquired::Ready(Self::drawable(&swapchain, index, semaphore))
			},
			Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
				state.free.push(semaphore);
				state.timeouts += 1;
				if state.timeouts >= TIMEOUTS_BEFORE_REPLACING {
					tracing::warn!(
						timeouts = state.timeouts,
						"no swapchain image in time; replacing the swapchain"
					);
					state.outdated = true;
				}
				Acquired::Timeout
			},
			Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
				state.free.push(semaphore);
				state.outdated = true;
				Acquired::Outdated
			},
			Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
				state.free.push(semaphore);
				state.lost = true;
				Acquired::Lost
			},
			Err(e) => {
				state.free.push(semaphore);
				drop(state);
				core.faults.raise(core.error("acquiring an image", e));
				Acquired::Lost
			},
		}
	}
}

#[cfg(test)]
impl Swapchain {
	/// A swapchain of one image with no window behind it: Vulkan ignores
	/// destroying its null handles.
	pub fn windowless(core: &Arc<Core>) -> Arc<Self> {
		let surface = Arc::new(SurfaceHandle {
			core: Arc::clone(core),
			raw: vk::SurfaceKHR::null(),
			#[cfg(target_os = "linux")]
			commits: None,
			#[cfg(target_os = "linux")]
			xcb_owner: None,
		});
		let handle =
			Arc::new(SwapHandle { core: Arc::clone(core), raw: vk::SwapchainKHR::null(), surface });
		// SAFETY: the device is live.
		let present = unsafe {
			core
				.raw
				.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
		}
		.unwrap();
		Arc::new(Self {
			core: Arc::clone(core),
			handle,
			images: Vec::new(),
			present: vec![present],
			fresh: vec![AtomicBool::new(false)],
			transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
			#[cfg(target_os = "linux")]
			generation: 0,
			state: Mutex::default(),
		})
	}

	/// Its image, standing in as `texture`, as acquired with `semaphore`.
	pub fn drawable(self: &Arc<Self>, texture: Texture, semaphore: vk::Semaphore) -> Drawable {
		Drawable { texture, image: Some((Arc::clone(self), 0, semaphore)) }
	}

	/// The semaphores the next acquire may take or a drop destroys.
	pub fn free(&self) -> Vec<vk::Semaphore> {
		self.state.lock().free.clone()
	}
}

#[cfg(test)]
mod tests {
	use ash::vk::{CompositeAlphaFlagsKHR as A, Extent2D};

	use super::{SwapState, composite_alpha, hidden, image_count};

	#[test]
	fn a_window_without_area_takes_no_swapchain() {
		assert!(hidden(Extent2D { width: 0, height: 0 }));
		assert!(hidden(Extent2D { width: 640, height: 0 }));
		assert!(!hidden(Extent2D { width: 1, height: 1 }));
		// Wayland leaves the size to the swapchain, up to the device's limit.
		assert!(!hidden(Extent2D { width: 16384, height: 16384 }));
	}

	#[test]
	fn a_suboptimal_swapchain_is_replaced_once_and_its_replacement_kept() {
		let mut first = SwapState::default();
		first.suboptimal();
		assert!(first.outdated, "the first suboptimal report replaces the swapchain");
		// A window system that calls every swapchain suboptimal would
		// otherwise replace one per frame.
		let mut replacement =
			SwapState { after_suboptimal: first.suboptimal, ..SwapState::default() };
		replacement.suboptimal();
		assert!(!replacement.outdated, "the replacement stays");
	}

	#[test]
	fn latency_is_the_images_waiting_beside_the_one_drawn() {
		use ash::vk::PresentModeKHR as M;
		assert_eq!(image_count(2, M::FIFO, 2, 0), 3);
		assert_eq!(image_count(1, M::FIFO, 3, 8), 3);
		assert_eq!(image_count(3, M::FIFO, 2, 3), 3);
		// Mailbox keeps an image free beside the two the compositor holds.
		assert_eq!(image_count(1, M::MAILBOX, 2, 0), 3);
		assert_eq!(image_count(3, M::MAILBOX, 2, 4), 4);
	}

	#[test]
	fn translucent_swapchains_composite_premultiplied_where_offered() {
		assert_eq!(composite_alpha(false, A::OPAQUE | A::PRE_MULTIPLIED), A::PRE_MULTIPLIED);
		assert_eq!(composite_alpha(true, A::OPAQUE | A::PRE_MULTIPLIED), A::OPAQUE);
		// Android offers opaque and inherit.
		assert_eq!(composite_alpha(false, A::OPAQUE | A::INHERIT), A::INHERIT);
		assert_eq!(composite_alpha(true, A::INHERIT), A::INHERIT);
	}
}
