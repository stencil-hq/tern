//! Makes image textures away from the thread that draws.
//!
//! The driver can sit in the call that makes a texture for seconds: short of
//! memory, it first pages other resources out. A window asks for an
//! [`ImageRoom`] ahead, paints without the image while the driver is at it,
//! and uploads the image once the room is there.

use std::{sync::Arc, time::Instant};

use parking_lot::{Condvar, Mutex};
use stencil_thread::{Qos, Wake, blocking};

use crate::{
	DeviceUse,
	discard::discard,
	gpu::{Device, Texture},
	image::ImageLayout,
	renderer::ImageEntry,
};

/// The texture a new image goes into, perhaps still being made
/// ([`Renderer::reserve_image`](crate::Renderer::reserve_image)).
#[derive(Debug)]
pub struct ImageRoom(pub(crate) Room);

/// Where an [`ImageRoom`]'s texture comes from.
#[derive(Debug)]
pub enum Room {
	/// A freed image lends its own.
	Spare(Box<ImageEntry>),
	/// The background thread makes one.
	New(Arc<Order>),
}

impl ImageRoom {
	/// Whether uploading into it waits for no driver.
	pub fn ready(&self) -> bool {
		match &self.0 {
			Room::Spare(_) => true,
			Room::New(order) => matches!(*order.state.lock(), State::Made(_)),
		}
	}

	/// Waits for it to be [`ready`](Self::ready), until `deadline` at most.
	/// Whether it is.
	pub fn ready_by(&self, deadline: Instant) -> bool {
		let Room::New(order) = &self.0 else {
			return true;
		};
		let mut state = order.state.lock();
		order
			.made
			.wait_while_until(&mut state, |state| matches!(state, State::Making(_)), deadline);
		matches!(*state, State::Made(_))
	}

	/// Calls `wake` once it is [`ready`](Self::ready): at once if it is.
	pub fn wake_when_ready(&self, wake: Wake) {
		if let Room::New(order) = &self.0
			&& let State::Making(waiting) = &mut *order.state.lock()
		{
			*waiting = wake;
			return;
		}
		wake.wake();
	}
}

/// A texture asked for.
#[derive(Debug)]
pub struct Order {
	pub layout: ImageLayout,
	state:      Mutex<State>,
	/// Notified as `state` turns [`State::Made`].
	made:       Condvar,
}

/// How far an [`Order`] is.
enum State {
	/// Wakes this once made.
	Making(Wake),
	/// `None` once taken, or when making it panicked.
	Made(Option<Texture>),
}

impl std::fmt::Debug for State {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Making(_) => "Making",
			Self::Made(_) => "Made",
		})
	}
}

impl Order {
	/// The texture, waiting until it is made. `None` when making it panicked.
	pub fn take(&self) -> Option<Texture> {
		let mut state = self.state.lock();
		self
			.made
			.wait_while(&mut state, |state| matches!(state, State::Making(_)));
		match &mut *state {
			State::Making(_) => None,
			State::Made(texture) => texture.take(),
		}
	}

	/// Hands `texture` over, unless one was before.
	fn finish(&self, texture: Option<Texture>) {
		let mut state = self.state.lock();
		let State::Making(wake) = &mut *state else {
			return;
		};
		let wake = std::mem::take(wake);
		*state = State::Made(texture);
		drop(state);
		self.made.notify_all();
		wake.wake();
	}
}

impl Drop for Order {
	fn drop(&mut self) {
		// Its image went meanwhile.
		if let State::Made(texture) = self.state.get_mut() {
			discard(texture.take());
		}
	}
}

/// An [`Order`] for the background thread.
struct Job {
	device: Device,
	order:  Arc<Order>,
}

impl Job {
	fn run(self) {
		// Nobody else holds it: its image went meanwhile.
		if Arc::strong_count(&self.order) > 1 {
			let texture = self.device.texture(&self.order.layout.desc());
			self.order.finish(Some(texture));
		}
	}
}

impl Drop for Job {
	fn drop(&mut self) {
		// Only a panic leaves it unfinished: whoever waits must not for ever.
		self.order.finish(None);
	}
}

/// What waits to be made, and whether a thread is making it.
struct Orders {
	waiting: Vec<Job>,
	/// One thread makes everything, so a driver stuck in one call holds up
	/// one thread rather than another for every image that comes.
	making:  bool,
}

static ORDERS: Mutex<Orders> = Mutex::new(Orders { waiting: Vec::new(), making: false });

/// Has the background thread make a texture of `layout`.
pub fn order(device: &Device, layout: ImageLayout) -> Arc<Order> {
	let order = Arc::new(Order {
		layout,
		state: Mutex::new(State::Making(Wake::Noop)),
		made: Condvar::new(),
	});
	let job = Job { device: device.clone(), order: Arc::clone(&order) };
	let mut orders = ORDERS.lock();
	orders.waiting.push(job);
	if std::mem::replace(&mut orders.making, true) {
		return order;
	}
	drop(orders);
	let device_use = DeviceUse::begin();
	let run = move || {
		make_waiting();
		// The device's last handle may have been a job's.
		drop(device_use);
	};
	if let Err(error) = blocking::run(Qos::User, run) {
		tracing::debug!(%error, "no thread to make image textures on");
		make_waiting();
	}
	order
}

/// Makes what waits until nothing does.
fn make_waiting() {
	loop {
		let waiting = {
			let mut orders = ORDERS.lock();
			if orders.waiting.is_empty() {
				orders.making = false;
				return;
			}
			std::mem::take(&mut orders.waiting)
		};
		for job in waiting {
			let run = std::panic::AssertUnwindSafe(|| {
				#[cfg(any(target_os = "macos", target_os = "ios"))]
				objc2::rc::autoreleasepool(|_| job.run());
				#[cfg(not(any(target_os = "macos", target_os = "ios")))]
				job.run();
			});
			// The panic hook reported it, and the job's drop told who waits.
			let _ = std::panic::catch_unwind(run);
		}
	}
}
