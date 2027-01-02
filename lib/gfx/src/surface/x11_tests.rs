//! Real Vulkan WSI with X11 replies held by a second client on a private X
//! server.

use std::{
	env,
	ffi::CString,
	num::NonZeroU32,
	ptr::NonNull,
	sync::{Arc, OnceLock},
	time::{Duration, Instant},
};

use stencil_thread::{Builder, Qos};
use x11rb::{
	connection::Connection as _,
	protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass},
	xcb_ffi::XCBConnection,
};

use super::{Acquired, Presented, Surface};
use crate::{Gpu, GpuOptions, gpu::Api};

struct WindowOwner {
	conn:   &'static XCBConnection,
	window: u32,
}

impl Drop for WindowOwner {
	fn drop(&mut self) {
		let _ = self.conn.destroy_window(self.window);
		let _ = self.conn.flush();
	}
}

#[test]
#[ignore = "requires a private X server (STENCIL_TEST_X11_DISPLAY) and a Vulkan X11 driver"]
fn x11_replacement_does_not_wait_for_geometry() {
	let name = CString::new(env::var("STENCIL_TEST_X11_DISPLAY").unwrap()).unwrap();
	static XCB: OnceLock<(XCBConnection, usize)> = OnceLock::new();
	let (conn, screen) = XCB.get_or_init(|| XCBConnection::connect(Some(&name)).unwrap());
	let screen = *screen;
	let raw = NonNull::new(conn.get_raw_xcb_connection()).unwrap();
	let root = conn.setup().roots[screen].root;
	let window = conn.generate_id().unwrap();
	conn
		.create_window(
			x11rb::COPY_DEPTH_FROM_PARENT,
			window,
			root,
			0,
			0,
			64,
			64,
			0,
			WindowClass::INPUT_OUTPUT,
			x11rb::COPY_FROM_PARENT,
			&CreateWindowAux::new(),
		)
		.unwrap()
		.check()
		.unwrap();
	conn.map_window(window).unwrap().check().unwrap();

	let options = GpuOptions { prefer: Some(Api::Vulkan), ..GpuOptions::default() };
	// SAFETY: the connection is static and the window lives until it
	// disconnects.
	let gpu = unsafe { Gpu::new_on_xcb(raw, screen as i32, options, |_| {}) }.unwrap();
	assert_eq!(gpu.info.backend, "Vulkan");
	let owner = Arc::new(WindowOwner { conn, window });
	// SAFETY: the connection is static and the owner retains the window.
	let mut surface = unsafe {
		Surface::from_xcb(&gpu, raw, screen as i32, NonZeroU32::new(window).unwrap(), owner)
	}
	.unwrap();
	surface.try_configure(&gpu, 64, 64).unwrap();
	assert!(matches!(surface.acquire(&gpu), Acquired::Drawable(_)));

	let (grabber, _) = XCBConnection::connect(Some(&name)).unwrap();
	grabber.grab_server().unwrap().check().unwrap();
	grabber
		.configure_window(window, &ConfigureWindowAux::new().width(96).height(80))
		.unwrap()
		.check()
		.unwrap();
	// Always let the server answer eventually, so a synchronous query fails
	// the assertion instead of hanging the test.
	let (allow_reply, release) = flume::bounded::<()>(0);
	let guard = Builder::new("x11-reply", Qos::User)
		.spawn(move || {
			let released = release.recv_timeout(Duration::from_secs(2)).is_ok();
			grabber.ungrab_server().unwrap().check().unwrap();
			released
		})
		.unwrap();

	surface.try_configure(&gpu, 80, 72).unwrap();
	assert!(!surface.buffer_free(), "the replacement waited for X11 geometry");
	surface.try_configure(&gpu, 96, 80).unwrap();
	assert!(matches!(surface.acquire(&gpu), Acquired::Skip(Presented::Late)));
	allow_reply.send(()).unwrap();
	assert!(guard.join().unwrap());

	let start = Instant::now();
	loop {
		if surface.buffer_free()
			&& let Acquired::Drawable(drawable) = surface.acquire(&gpu)
		{
			assert_eq!(drawable.texture().size(), [96, 80]);
			break;
		}
		assert!(start.elapsed() < Duration::from_secs(2), "no drawable after X11 answered");
		std::thread::sleep(Duration::from_millis(1));
	}
}
