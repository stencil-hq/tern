//! Window presentation target: a `CAMetalLayer` on macOS and iOS, a Win32
//! window (a DXGI flip-model swapchain on a `DirectComposition` visual over
//! its client area, below its child windows) on Windows, a Wayland surface
//! or an X window on Linux, an `ANativeWindow` on Android, an `OHNativeWindow`
//! on `HarmonyOS`, an HTML canvas on wasm32.

#[cfg(windows)]
use std::num::NonZeroIsize;
#[cfg(linux_desktop)]
use std::num::NonZeroU32;
#[cfg(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "linux",
	target_os = "android"
))]
use std::{ffi::c_void, ptr::NonNull};

#[cfg(native)]
use crate::canvas::Showing;
use crate::{
	Error, Gpu, RenderOptions,
	gpu::{self, Format, Pacing, SurfaceConfig, SurfaceTarget},
};

/// What became of a frame [`Renderer::present`](crate::Renderer::present)
/// was asked to present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
	/// It is on its way to the screen, or already there: a window frame that
	/// changed nothing since the last one shown presents nothing
	/// ([`Renderer::present`](crate::Renderer::present)).
	Shown,
	/// Skipped: the surface is unconfigured (zero size) or occluded. A
	/// resize or the window showing again brings the next frame.
	Hidden,
	/// Skipped: no drawable came in time, or the surface stayed outdated.
	/// Nothing else asks for the next frame, so the caller should.
	Late,
}

/// Owner of drawable presentation on an Apple window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationMode {
	/// Metal may schedule a present off the window thread.
	AsyncCourier,
	/// Present on the thread committing the Core Animation transaction.
	SyncTransaction,
}

impl PresentationMode {
	/// Live resizing presents inside the window's transaction.
	pub const fn for_resize(live: bool) -> Self {
		if live {
			Self::SyncTransaction
		} else {
			Self::AsyncCourier
		}
	}

	#[cfg(any(test, target_os = "macos", target_os = "ios"))]
	pub(crate) fn transition(
		self,
		next: Self,
		drain: impl FnOnce(),
		switch: impl FnOnce(Self),
	) -> Self {
		if self != next {
			drain();
			switch(next);
		}
		next
	}
}

#[cfg(test)]
#[test]
fn presentation_mode_drains_before_switching_and_never_for_the_same_mode() {
	use std::cell::Cell;
	let step = Cell::new(0);
	let switched = PresentationMode::AsyncCourier.transition(
		PresentationMode::SyncTransaction,
		|| assert_eq!(step.replace(1), 0),
		|next| {
			assert_eq!(next, PresentationMode::SyncTransaction);
			assert_eq!(step.replace(2), 1);
		},
	);
	assert_eq!((step.get(), switched), (2, PresentationMode::SyncTransaction));
	switched.transition(switched, || panic!("already synchronous"), |_| panic!("unexpected toggle"));
}

/// What [`Surface::acquire`] got.
pub enum Acquired {
	/// A drawable to draw and present.
	Drawable(gpu::Drawable),
	/// Nothing this refresh ([`Presented::Hidden`] or [`Presented::Late`]).
	Skip(Presented),
}

/// A presentable swapchain on a `CAMetalLayer`, a Win32 window, a Wayland
/// surface, an X window, an `ANativeWindow`, an `OHNativeWindow` or an HTML
/// canvas.
#[derive(Debug)]
pub struct Surface {
	inner:                 gpu::Surface,
	/// How it is, or is to be, set up; its size is the last one asked for.
	pub(crate) config:     SurfaceConfig,
	pub(crate) configured: bool,
	/// Optional content placement inside a larger native surface, device
	/// pixels `[left, top, width, height]`; other hosts use the full surface.
	pub(crate) content:    Option<[u32; 4]>,
	/// It can composite premultiplied content with what lies behind it.
	translucent:           bool,
	/// The pacings it offers.
	pacings:               Vec<Pacing>,
	/// The frame the renderer's courier thread is presenting into the
	/// surface ([`Renderer::present`](crate::Renderer::present), where it
	/// shows frames ahead): the drawable it holds is out until then, so
	/// whatever reconfigures or drops the surface waits for it first
	/// ([`Self::settle`]).
	#[cfg(native)]
	showing:               parking_lot::Mutex<Option<Showing>>,
}

impl Surface {
	/// Wraps a `CAMetalLayer` (e.g. an `NSView`'s or `UIView`'s backing
	/// layer).
	///
	/// # Safety
	///
	/// `layer` must point to a live `CAMetalLayer` that outlives the returned
	/// surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub unsafe fn from_metal_layer(gpu: &Gpu, layer: NonNull<c_void>) -> Result<Self, Error> {
		// SAFETY: the caller guarantees `layer` is a live CAMetalLayer that
		// outlives the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Layer(layer)) }?;
		Self::new(inner)
	}

	/// Wraps the client area of the Win32 window `hwnd`: a `DirectComposition`
	/// visual over it, below its child windows (web views), holding the
	/// swapchain, which composites with alpha once [`Self::set_opaque`] makes
	/// it translucent. Pixels it leaves transparent show the window's
	/// redirection surface, or, for a window without one
	/// (`WS_EX_NOREDIRECTIONBITMAP`), its DWM backdrop and the desktop.
	///
	/// # Safety
	///
	/// `hwnd` must be a live window that outlives the returned surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(windows)]
	pub unsafe fn from_hwnd(gpu: &Gpu, hwnd: NonZeroIsize) -> Result<Self, Error> {
		// SAFETY: the caller guarantees `hwnd` is a live window that outlives
		// the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Hwnd(hwnd)) }?;
		Self::new(inner)
	}

	/// Wraps the Wayland surface `surface` (a `wl_surface`) of the
	/// connection `display` (its `wl_display`, the one the device was opened
	/// on: [`Gpu::new_on_wayland`]).
	///
	/// # Safety
	///
	/// `display` and `surface` must be live. `commits` must keep them alive
	/// through its last reference and coordinate all host commits to this
	/// `wl_surface`, suspending presentation before unmapping it.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(linux_desktop)]
	pub unsafe fn from_wayland(
		gpu: &Gpu,
		display: NonNull<c_void>,
		surface: NonNull<c_void>,
		commits: std::sync::Arc<stencil_thread::CommitGate>,
	) -> Result<Self, Error> {
		// SAFETY: the caller guarantees both objects live as long as the
		// gate, retained by every native presentation target.
		let inner = unsafe {
			gpu.device
				.surface(SurfaceTarget::Wayland { display, surface, commits })
		}?;
		Self::new(inner)
	}

	/// Wraps the X window `window` on `screen` of the connection
	/// `connection` (its `xcb_connection_t`, the one the device was opened
	/// on: [`Gpu::new_on_xcb`]). A window of a 32-bit visual gets a
	/// translucent swapchain where the driver offers premultiplied alpha.
	///
	/// # Safety
	///
	/// `connection` and `window` must be live and outlive the returned
	/// surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(linux_desktop)]
	pub unsafe fn from_xcb(
		gpu: &Gpu,
		connection: NonNull<c_void>,
		screen: i32,
		window: NonZeroU32,
	) -> Result<Self, Error> {
		// SAFETY: the caller guarantees both are live and outlive the surface.
		let inner = unsafe {
			gpu.device
				.surface(SurfaceTarget::Xcb { connection, screen, window })
		}?;
		Self::new(inner)
	}

	/// Wraps the Android window `window` (an `ANativeWindow`).
	///
	/// # Safety
	///
	/// `window` must be live and outlive the returned surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(target_os = "android")]
	pub unsafe fn from_android_window(gpu: &Gpu, window: NonNull<c_void>) -> Result<Self, Error> {
		// SAFETY: the caller guarantees the window is live and outlives the
		// surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Window(window)) }?;
		Self::new(inner)
	}

	/// Wraps an `XComponent`'s `OHNativeWindow`.
	///
	/// # Safety
	/// `window` must stay live until the returned surface is dropped.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(target_env = "ohos")]
	pub unsafe fn from_ohos_window(gpu: &Gpu, window: NonNull<c_void>) -> Result<Self, Error> {
		// SAFETY: the caller keeps the native window alive for the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Window(window)) }?;
		Self::new(inner)
	}

	/// Presents into `canvas` through the browser's WebGPU canvas context.
	/// [`Self::configure`] also sets the canvas's backing size.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(wasm)]
	pub fn from_canvas(gpu: &Gpu, canvas: web_sys::HtmlCanvasElement) -> Result<Self, Error> {
		// SAFETY: the canvas is owned by the target, so it lives as long as
		// the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Canvas(canvas)) }?;
		Self::new(inner)
	}

	/// An unconfigured (zero-size) surface over `inner` (every platform
	/// constructor ends here): the first 8-bit format it offers, the default
	/// [`RenderOptions`]' presentation, opaque.
	fn new(inner: gpu::Surface) -> Result<Self, Error> {
		let caps = inner.caps();
		// Prefer the internal format on Android so a direct pass can share
		// its pipelines.
		let formats = if cfg!(target_os = "android") {
			[Format::Rgba8, Format::Bgra8]
		} else {
			[Format::Bgra8, Format::Rgba8]
		};
		let format = formats
			.into_iter()
			.find(|format| caps.formats.contains(format))
			.ok_or_else(|| {
				tracing::warn!(formats = ?caps.formats, "the surface offers no 8-bit format");
				Error::NoSurfaceFormat
			})?;
		let defaults = RenderOptions::default();
		let config = SurfaceConfig {
			format,
			size: [0, 0],
			pacing: pacing(&caps.pacings, defaults.vsync),
			opaque: true,
			latency: defaults.frame_latency,
		};
		tracing::info!(
			?format,
			pacing = ?config.pacing,
			formats = ?caps.formats,
			pacings = ?caps.pacings,
			translucent = caps.translucent,
			"surface created"
		);
		Ok(Self {
			inner,
			config,
			configured: false,
			content: None,
			translucent: caps.translucent,
			pacings: caps.pacings,
			#[cfg(native)]
			showing: parking_lot::Mutex::new(None),
		})
	}

	/// Whether the native window needs a new Vulkan surface.
	#[cfg(target_env = "ohos")]
	pub fn lost(&self) -> bool {
		self.inner.lost()
	}

	#[cfg(target_env = "ohos")]
	pub(crate) fn presented(&self) -> bool {
		self.inner.presented()
	}

	/// The swapchain pixel format.
	pub const fn format(&self) -> Format {
		self.config.format
	}

	/// Current size in device px.
	pub const fn size(&self) -> (u32, u32) {
		(self.config.size[0], self.config.size[1])
	}

	/// Places the document inside a native surface that also contains
	/// system decorations. Rendering retains the document's pixel density,
	/// clears the surrounding pixels, and clips the final blit to this
	/// rectangle. A zero extent skips presentation.
	pub const fn set_content_rect(&mut self, rect: [u32; 4]) {
		self.content = Some(rect);
	}

	/// The document's actual drawable rectangle, bounded by the swapchain.
	pub(crate) fn content_rect(&self) -> [u32; 4] {
		content_rect(self.config.size, self.content)
	}

	/// Makes the swapchain opaque (the default: alpha is ignored) or
	/// composited with its alpha, so a transparent clear color and
	/// translucent content show what lies behind (e.g. a macOS vibrancy
	/// material behind a non-opaque `CAMetalLayer`, a Windows DWM backdrop
	/// behind a composition swapchain). The renderer's output is
	/// premultiplied. Returns whether the surface now composites with alpha
	/// as requested (`false` when it cannot and stays opaque). Reconfigures
	/// right away when configured, else applies with the next
	/// [`Self::configure`].
	pub fn set_opaque(&mut self, gpu: &Gpu, opaque: bool) -> bool {
		if !opaque && !self.translucent {
			return false;
		}
		if self.config.opaque != opaque {
			self.config.opaque = opaque;
			if self.configured {
				self.reconfigure(gpu);
			}
		}
		true
	}

	/// Applies `options`' presentation settings: vsync picks the pacing
	/// (FIFO, or Mailbox on Linux and Windows; without vsync Immediate, else
	/// Mailbox, where offered: [`pacing`]) and `frame_latency` (clamped to
	/// 1–3) the swapchain depth. Reconfigures right away when configured and
	/// changed, else applies with the next [`Self::configure`].
	pub fn set_options(&mut self, gpu: &Gpu, options: &RenderOptions) {
		let pacing = pacing(&self.pacings, options.vsync);
		let latency = options.frame_latency.clamp(1, 3);
		if self.config.pacing == pacing && self.config.latency == latency {
			return;
		}
		self.config.pacing = pacing;
		self.config.latency = latency;
		if self.configured {
			self.reconfigure(gpu);
		}
	}

	/// Resizes the swapchain; a zero dimension leaves it unconfigured (frames
	/// are skipped until a real size arrives). The pipelines frames draw into
	/// its format with start building off this thread ([`Gpu::warm`]).
	pub fn configure(&mut self, gpu: &Gpu, width_px: u32, height_px: u32) {
		if let Err(error) = self.try_configure(gpu, width_px, height_px) {
			gpu.device.faults().raise(error);
		}
	}

	/// [`Self::configure`], answering its failure instead of raising it as
	/// a fault of the device: for a caller that asks whether the device
	/// presents to the surface while other threads use the device (an
	/// [`crate::ErrorScope`] would collect their faults too).
	///
	/// # Errors
	/// The backend's, when it cannot make the swapchain.
	pub fn try_configure(&mut self, gpu: &Gpu, width_px: u32, height_px: u32) -> Result<(), Error> {
		gpu.warm_drawable(self.config.format);
		let max = gpu.device.caps().max_texture_size;
		self.config.size = [width_px.min(max), height_px.min(max)];
		if self.config.size.contains(&0) {
			self.configured = false;
			return Ok(());
		}
		self.apply()
	}

	/// Applies the configuration. A failure is a fault of the device (a
	/// window's setup then refuses it, [`crate::ErrorScope`]) and leaves the
	/// surface outdated, not hidden: it has a size to show in, so each frame
	/// tries again ([`Self::acquire`]) and is late until one takes.
	fn reconfigure(&mut self, gpu: &Gpu) {
		if let Err(error) = self.apply() {
			gpu.device.faults().raise(error);
		}
	}

	/// Applies the configuration, answering the backend's failure.
	fn apply(&mut self) -> Result<(), Error> {
		#[cfg(native)]
		self.settle_courier();
		tracing::debug!(config = ?self.config, "configuring the surface");
		self.configured = true;
		self.inner.configure(&self.config)
	}

	/// Toggles `CAMetalLayer.presentsWithTransaction` (synchronous presentation
	/// during live resize): each drawable inherits the mode it was acquired in.
	/// A change first settles the courier. Before turning transactions on,
	/// it also waits out the presents already handed to Metal: they read
	/// the flag when their scheduled handlers call `present`, not at submit.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub fn set_presentation_mode(&mut self, mode: PresentationMode) {
		let showing = &self.showing;
		self
			.inner
			.set_presentation_mode(mode, || Self::settle_showing(showing));
	}

	/// Retire the previous display's buffers before reconfiguring the window.
	/// Publish the first replacement inside the backing change's transaction.
	#[cfg(target_os = "macos")]
	pub fn reset_backing(&mut self) {
		self.set_presentation_mode(PresentationMode::SyncTransaction);
		self.inner.reset_backing();
	}

	/// Whether to start drawing a frame now. A full drawable pool or swap
	/// queue costs a refresh rather than uploads and passes for an unshown
	/// frame.
	pub fn buffer_free(&self) -> bool {
		// Submitting and presenting run on the courier thread there and can
		// block for seconds (D3D11 Signal/Present under DWM or driver
		// contention, Vulkan vkQueuePresentKHR on llvmpipe or with a
		// compositor holding buffers): defer the next frame until that one
		// lands instead of blocking the UI thread in `settle_courier()`.
		#[cfg(any(windows, linux_desktop))]
		if self.showing.lock().as_ref().is_some_and(Showing::busy) {
			return false;
		}
		self.inner.buffer_free()
	}

	/// What the display did with this window's frames (macOS: estimated
	/// from the surfaces the window server released).
	#[cfg(target_os = "macos")]
	pub fn display_monitor(&self) -> crate::presentation::DisplayMonitor {
		self.inner.display_monitor()
	}

	/// Accounts for the frames the window server showed since the last call,
	/// with the refresh that began at `vsync` (`CACurrentMediaTime`
	/// seconds): the window calls it once per refresh (macOS).
	#[cfg(target_os = "macos")]
	pub fn observe_presentation(&self, vsync: f64) {
		self.inner.observe_presentation(vsync);
	}

	/// Whether the next frame presents inside the Core Animation transaction
	/// ([`Self::set_presentation_mode`]): on the thread committing it,
	/// never on the renderer's courier thread.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub(crate) const fn presents_with_transaction(&self) -> bool {
		matches!(self.inner.presentation_mode(), PresentationMode::SyncTransaction)
	}

	/// Whether the next frame presents inside a Core Animation transaction:
	/// never off Apple's hosts.
	#[cfg(not(any(target_os = "macos", target_os = "ios", wasm)))]
	#[expect(
		clippy::unused_self,
		reason = "same signature as the Apple variant, which reads the layer"
	)]
	pub(crate) const fn presents_with_transaction(&self) -> bool {
		false
	}

	/// Acquires the next drawable, reconfiguring once when outdated. Skips
	/// the frame while unconfigured or occluded ([`Presented::Hidden`]) and
	/// when no drawable came in time or the surface stayed outdated
	/// ([`Presented::Late`]).
	pub(crate) fn acquire(&mut self, gpu: &Gpu) -> Acquired {
		// One drawable is out to the courier at a time. Once submitted,
		// its scheduled Metal present can overlap acquiring the next one.
		#[cfg(native)]
		self.settle_courier();
		for attempt in 0..2 {
			if !self.configured {
				return Acquired::Skip(Presented::Hidden);
			}
			match self.inner.acquire() {
				gpu::Acquired::Ready(drawable) => return Acquired::Drawable(drawable),
				gpu::Acquired::Occluded => return Acquired::Skip(Presented::Hidden),
				gpu::Acquired::Timeout => {
					tracing::debug!("no drawable in time");
					return Acquired::Skip(Presented::Late);
				},
				gpu::Acquired::Outdated => {
					tracing::debug!(attempt, "surface outdated");
					if attempt == 0 {
						self.reconfigure(gpu);
					}
				},
				gpu::Acquired::Lost => {
					tracing::warn!(attempt, "surface lost");
					if cfg!(target_env = "ohos") {
						break;
					}
					if attempt == 0 {
						self.reconfigure(gpu);
					}
				},
			}
		}
		Acquired::Skip(Presented::Late)
	}

	/// `frame` is on its way to the surface from another thread
	/// ([`Self::settle`] waits for it).
	#[cfg(native)]
	pub(crate) fn showing(&self, frame: Showing) {
		*self.showing.lock() = Some(frame);
	}

	/// Returns once no frame is on its way to the surface from another
	/// thread: the swapchain is the caller's to acquire from, reconfigure
	/// or drop. On Metal this includes the presents already submitted to
	/// its scheduling thread, but does not wait for display scanout.
	#[cfg(native)]
	pub fn settle(&self) {
		self.settle_courier();
		#[cfg(any(target_os = "macos", target_os = "ios"))]
		self.inner.wait_for_presents();
	}

	/// Waits only until the courier has handed the frame to the graphics API.
	#[cfg(native)]
	fn settle_courier(&self) {
		Self::settle_showing(&self.showing);
	}

	#[cfg(native)]
	fn settle_showing(showing: &parking_lot::Mutex<Option<Showing>>) {
		let frame = showing.lock().take();
		if let Some(frame) = frame {
			frame.wait();
		}
	}
}

#[cfg(native)]
impl Drop for Surface {
	fn drop(&mut self) {
		// Metal drains scheduled presents when the inner surface drops.
		self.settle_courier();
	}
}

/// Bounds placement without rescaling or allowing a GPU viewport outside
/// the target, including during a native resize.
fn content_rect([width, height]: [u32; 2], requested: Option<[u32; 4]>) -> [u32; 4] {
	let [left, top, w, h] = requested.unwrap_or([0, 0, width, height]);
	let left = left.min(width);
	let top = top.min(height);
	[left, top, w.min(width - left), h.min(height - top)]
}

/// The pacing for `vsync` among the surface's `offered`.
///
/// With vsync: FIFO, or Mailbox on display-paced desktop hosts where
/// offered. Their hosts already pace frames on the display (Wayland's frame
/// callbacks, the X11 host's refresh-rate timer, `DwmFlush`). FIFO can block
/// the presenting UI thread for a refresh once frames queue (or indefinitely
/// while a Mesa window is hidden), holding back input and the next display
/// callback. Mailbox still never tears: the compositor shows the newest whole
/// frame at each refresh. Android keeps FIFO: its frames start on the
/// Choreographer's callback, and Mailbox (swap interval 0) queues none
/// ahead there, so one that misses `SurfaceFlinger`'s deadline repeats the
/// last and the next one replaces it: motion stutters, where FIFO shows each
/// a refresh later.
/// Without: Immediate (may tear), else Mailbox, else FIFO (always offered).
fn pacing(offered: &[Pacing], vsync: bool) -> Pacing {
	use Pacing::{Fifo, Immediate, Mailbox};
	let paced = cfg!(any(linux_desktop, target_os = "windows"));
	let wanted: &[Pacing] = match (vsync, paced) {
		(true, true) => &[Mailbox],
		(true, false) => &[],
		(false, _) => &[Immediate, Mailbox],
	};
	wanted
		.iter()
		.copied()
		.find(|pacing| offered.contains(pacing))
		.unwrap_or(Fifo)
}

#[cfg(test)]
mod tests {
	use super::{Pacing, content_rect, pacing};

	#[test]
	fn vsync_prefers_fifo_except_on_display_paced_desktops() {
		use Pacing::{Fifo, Mailbox};
		let offered = &[Fifo, Mailbox];
		#[cfg(not(any(windows, linux_desktop)))]
		assert_eq!(pacing(offered, true), Fifo);
		#[cfg(any(windows, linux_desktop))]
		assert_eq!(pacing(offered, true), Mailbox);
		assert_eq!(pacing(&[Fifo], true), Fifo);
		assert_eq!(pacing(offered, false), Mailbox);
	}

	#[test]
	fn stale_or_empty_content_cannot_escape_the_surface() {
		assert_eq!(content_rect([1080, 1200], Some([0, 113, 1080, 2368])), [0, 113, 1080, 1087]);
		assert_eq!(content_rect([1080, 1200], Some([2000, 1300, 10, 10])), [1080, 1200, 0, 0]);
		assert_eq!(content_rect([0, 0], Some([0, 113, 1080, 2368])), [0, 0, 0, 0]);
		assert_eq!(content_rect([1080, 2520], Some([0, 0, 0, 0])), [0, 0, 0, 0]);
	}
}
