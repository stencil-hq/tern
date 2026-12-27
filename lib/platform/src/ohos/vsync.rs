use std::{ffi::c_void, ptr::NonNull};

use super::{Message, post};

#[repr(C)]
struct RateRange {
	min:      i32,
	max:      i32,
	expected: i32,
}

#[link(name = "native_vsync")]
unsafe extern "C" {
	fn OH_NativeVSync_Create(name: *const libc::c_char, length: u32) -> *mut c_void;
	fn OH_NativeVSync_RequestFrame(
		vsync: *mut c_void,
		callback: extern "C" fn(i64, *mut c_void),
		data: *mut c_void,
	) -> i32;
	fn OH_NativeVSync_GetPeriod(vsync: *mut c_void, period: *mut i64) -> i32;
	fn OH_NativeVSync_SetExpectedFrameRateRange(vsync: *mut c_void, range: *mut RateRange) -> i32;
	fn OH_NativeVSync_Destroy(vsync: *mut c_void);
}

pub(super) struct VSync(NonNull<c_void>);

extern "C" fn tick(timestamp: i64, token: *mut c_void) {
	post(Message::Frame(token.addr(), timestamp as f64 / 1e9));
}

impl VSync {
	pub fn new() -> Option<Self> {
		// SAFETY: the name is static and contains seven bytes before the NUL.
		NonNull::new(unsafe { OH_NativeVSync_Create(c"Stencil".as_ptr(), 7) }).map(Self)
	}

	pub fn request(&self, generation: usize) -> bool {
		// SAFETY: the handle is live and tick only reads the token as an integer.
		unsafe {
			OH_NativeVSync_RequestFrame(
				self.0.as_ptr(),
				tick,
				std::ptr::without_provenance_mut(generation),
			) == 0
		}
	}

	pub fn set_rate(&self, hz: i32) {
		let mut range = RateRange { min: hz.min(60), max: hz, expected: hz };
		// SAFETY: the handle is live and the range has the SDK's three int32_t
		// fields.
		let rc = unsafe { OH_NativeVSync_SetExpectedFrameRateRange(self.0.as_ptr(), &raw mut range) };
		if rc != 0 {
			tracing::debug!(rc, hz, "vsync rate request declined");
		}
	}

	pub fn period(&self) -> Option<f64> {
		let mut ns = 0;
		// SAFETY: the handle is live and the output points to a writable integer.
		let rc = unsafe { OH_NativeVSync_GetPeriod(self.0.as_ptr(), &raw mut ns) };
		(rc == 0 && ns > 0).then_some(ns as f64 / 1e9)
	}
}

impl Drop for VSync {
	fn drop(&mut self) {
		// SAFETY: this is the single owner of the handle.
		unsafe { OH_NativeVSync_Destroy(self.0.as_ptr()) };
	}
}
