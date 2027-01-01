//! Text Input Sources: the active keyboard layout, for layout-dependent
//! defaults ([`crate::keyboard_layout`]) and global-shortcut key lookup.

use std::{ffi::c_void, ptr::NonNull};

use objc2::MainThreadMarker;
use objc2_core_foundation::{CFRetained, CFString, CFType};

/// `TISInputSourceRef`.
pub(super) type InputSourceRef = *mut c_void;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
	/// The current keyboard layout (+1 retained).
	pub(super) fn TISCopyCurrentKeyboardLayoutInputSource() -> InputSourceRef;
	/// The most recently used ASCII-capable keyboard layout (+1 retained).
	pub(super) fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> InputSourceRef;
	/// A property of an input source (not retained).
	pub(super) fn TISGetInputSourceProperty(
		source: InputSourceRef,
		key: *const c_void,
	) -> *const c_void;
	/// `kTISPropertyUnicodeKeyLayoutData`: the layout's `uchr` data (a
	/// `CFData`).
	pub(super) static kTISPropertyUnicodeKeyLayoutData: *const c_void;
	/// `kTISPropertyInputSourceID`: the source's reverse-DNS id (a
	/// `CFString`).
	static kTISPropertyInputSourceID: *const c_void;
}

/// The current keyboard layout's input source id; `None` off the main
/// thread (Text Input Sources asserts on it) or when there is none.
pub fn keyboard_layout() -> Option<String> {
	MainThreadMarker::new()?;
	// SAFETY: on the main thread, as the API requires; the +1 reference is
	// owned by `source` and released when it drops.
	let source = NonNull::new(unsafe { TISCopyCurrentKeyboardLayoutInputSource() })?;
	// SAFETY: a non-null result of a Copy function is a retained CF object.
	let source: CFRetained<CFType> = unsafe { CFRetained::from_raw(source.cast()) };
	let raw: *const CFType = &*source;
	// SAFETY: `raw` is a live input source and the key an immutable
	// HIToolbox constant; the result is borrowed from `source`.
	let id = unsafe { TISGetInputSourceProperty(raw.cast_mut().cast(), kTISPropertyInputSourceID) };
	// SAFETY: `kTISPropertyInputSourceID` is documented as a `CFString`, alive
	// while `source` is.
	let id = unsafe { id.cast::<CFString>().as_ref() }?;
	Some(id.to_string())
}
