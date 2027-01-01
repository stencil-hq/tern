//! A window whose Vulkan driver waits for a Wayland compositor that stopped
//! answering. A server of a few requests, in this process, stands in for the
//! compositor.

use std::{
	collections::HashSet,
	io::{Read, Write},
	os::unix::net::UnixStream,
	ptr::NonNull,
	sync::Arc,
	time::{Duration, Instant},
};

use stencil_thread::{Builder, CommitGate, Qos};
use wayland_client::{
	Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
	globals::{GlobalListContents, registry_queue_init},
	protocol::{wl_compositor::WlCompositor, wl_registry, wl_surface::WlSurface},
};

use super::{Acquired, Presented, Surface};
use crate::{
	Gpu, GpuOptions,
	gpu::{Api, SurfaceTarget},
};

/// How long the driver sits in a call at most: what waits for it takes that
/// long and fails its test.
const STALL: Duration = Duration::from_secs(5);

/// Serves one client until it hangs up: the globals a software Vulkan
/// driver needs, and an answer to each `wl_display.sync`.
fn serve(mut client: UnixStream) {
	const DISPLAY: u32 = 1;
	let mut registries = HashSet::new();
	loop {
		let mut header = [0; 8];
		if client.read_exact(&mut header).is_err() {
			return;
		}
		let (object, rest) = (word(&header, 0), word(&header, 1));
		let (opcode, len) = (rest & 0xffff, (rest >> 16) as usize);
		let mut body = vec![0; len - header.len()];
		if client.read_exact(&mut body).is_err() {
			return;
		}
		let mut events = Vec::new();
		match (object, opcode) {
			// sync: the callback is done, and its id free again.
			(DISPLAY, 0) => {
				let callback = word(&body, 0);
				event(&mut events, callback, 0, &0_u32.to_ne_bytes());
				event(&mut events, DISPLAY, 1, &callback.to_ne_bytes());
			},
			// get_registry
			(DISPLAY, 1) => {
				let registry = word(&body, 0);
				registries.insert(registry);
				for (name, interface, version) in [(1, "wl_compositor", 4), (2, "wl_shm", 1_u32)] {
					let mut args = u32::to_ne_bytes(name).to_vec();
					args.extend(((interface.len() + 1) as u32).to_ne_bytes());
					args.extend(interface.as_bytes());
					args.resize((args.len() + 1).next_multiple_of(4), 0);
					args.extend(version.to_ne_bytes());
					event(&mut events, registry, 0, &args);
				}
			},
			// bind: `wl_shm` lists its formats, ARGB8888 and XRGB8888.
			(registry, 0) if registries.contains(&registry) && word(&body, 0) == 2 => {
				let shm = word(&body, body.len() / 4 - 1);
				for format in [0_u32, 1] {
					event(&mut events, shm, 0, &format.to_ne_bytes());
				}
			},
			_ => {},
		}
		if client.write_all(&events).is_err() {
			return;
		}
	}
}

/// The `index`th 32-bit word of `bytes`.
const fn word(bytes: &[u8], index: usize) -> u32 {
	u32::from_ne_bytes(bytes.as_chunks().0[index])
}

/// Appends `object`'s event `opcode` with `args` to `events`.
fn event(events: &mut Vec<u8>, object: u32, opcode: u32, args: &[u8]) {
	events.extend(object.to_ne_bytes());
	events.extend((((args.len() + 8) as u32) << 16 | opcode).to_ne_bytes());
	events.extend(args);
}

struct Client;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
	fn event(
		_: &mut Self,
		_: &wl_registry::WlRegistry,
		_: wl_registry::Event,
		_: &GlobalListContents,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

delegate_noop!(Client: ignore WlCompositor);
delegate_noop!(Client: ignore WlSurface);

/// A Vulkan device and a window's configured surface on a new compositor;
/// `None` without libwayland or a Vulkan driver that presents to it.
fn window() -> Option<(Gpu, Surface)> {
	let (server, client) = UnixStream::pair().unwrap();
	Builder::new("compositor", Qos::User)
		.spawn(move || serve(server))
		.unwrap();
	let connection = Connection::from_socket(client).ok()?;
	let (globals, queue) = registry_queue_init::<Client>(&connection).unwrap();
	let window = globals
		.bind::<WlCompositor, _, _>(&queue.handle(), 4..=4, ())
		.unwrap()
		.create_surface(&queue.handle(), ());
	let display = NonNull::new(connection.backend().display_ptr().cast()).unwrap();
	let surface = NonNull::new(window.id().as_ptr().cast()).unwrap();
	let options = GpuOptions { prefer: Some(Api::Vulkan), ..GpuOptions::default() };
	// SAFETY: the connection is leaked below, so it outlives the device.
	let gpu = unsafe { Gpu::new_on_wayland(display, options, |_| {}) };
	std::mem::forget(connection);
	let gpu = gpu.ok().filter(|gpu| gpu.info.backend == "Vulkan")?;
	let commits = Arc::new(CommitGate::new(move || window.commit()));
	commits.resume();
	let target = SurfaceTarget::Wayland { display, surface, commits };
	// SAFETY: the gate holds the window, and the connection is leaked.
	let inner = unsafe { gpu.device.surface(target) }.ok()?;
	let mut surface = Surface::new(inner).unwrap();
	surface.try_configure(&gpu, 64, 64).unwrap();
	Some((gpu, surface))
}

/// A window resized, or replacing a swapchain it gets no images from, keeps
/// taking input while the driver makes the new one.
#[test]
fn replacing_a_swapchain_does_not_wait_for_a_stalled_compositor() {
	let Some((gpu, mut surface)) = window() else {
		return;
	};
	assert!(matches!(surface.acquire(&gpu), Acquired::Drawable(_)));

	let answer = gpu.device.stall_swapchains(STALL).unwrap();
	let start = Instant::now();
	surface.configure(&gpu, 128, 128);
	assert!(!surface.buffer_free(), "nothing to draw into yet");
	surface.configure(&gpu, 96, 80);
	assert!(matches!(surface.acquire(&gpu), Acquired::Skip(Presented::Late)));
	assert!(start.elapsed() < STALL, "the window waited for the compositor");

	drop(answer);
	let drawable = loop {
		if surface.buffer_free()
			&& let Acquired::Drawable(drawable) = surface.acquire(&gpu)
		{
			break drawable;
		}
		assert!(start.elapsed() < 4 * STALL, "the window never showed again");
		std::thread::sleep(Duration::from_millis(1));
	};
	assert_eq!(drawable.texture().size(), [96, 80], "the last size asked for shows");
}

/// Neither a window's last swapchain nor one still being made holds up its
/// closing.
#[test]
fn closing_a_window_does_not_wait_for_a_stalled_compositor() {
	for resized in [false, true] {
		let Some((gpu, mut surface)) = window() else {
			return;
		};
		let _answer = gpu.device.stall_swapchains(STALL).unwrap();
		let start = Instant::now();
		if resized {
			surface.configure(&gpu, 128, 128);
		}
		drop(surface);
		assert!(start.elapsed() < STALL, "resized: {resized}");
	}
}
