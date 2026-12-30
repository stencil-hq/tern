//! FXC, the system's HLSL compiler (`D3DCompile` of `d3dcompiler_47.dll`),
//! loaded by the first compile: a launch that finds every stage among the
//! [`shipped`](super::shipped) ones or in the [`cache`](super::cache) never
//! loads it.
//!
//! The library comes from the system folder only: another program's
//! compiler on `PATH` is never loaded (a `dxcompiler.dll` found that way
//! crashed the process under wgpu).

use std::{
	ffi::{CString, c_void},
	hash::Hash,
	path::PathBuf,
	sync::{Arc, LazyLock, OnceLock},
};

use parking_lot::Mutex;
use stencil_hash::HashMap;
use windows::{
	Win32::{
		Graphics::Direct3D::{Fxc::D3DCOMPILE_ENABLE_STRICTNESS, ID3DBlob},
		System::{
			LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
			SystemInformation::GetSystemDirectoryW,
		},
	},
	core::{HRESULT, PCSTR, s, w},
};

/// `D3DCompile`, with the include handler and macros it is never given as
/// plain pointers.
type D3DCompile = unsafe extern "system" fn(
	source: *const c_void,
	len: usize,
	name: PCSTR,
	defines: *const c_void,
	include: *mut c_void,
	entry: PCSTR,
	target: PCSTR,
	flags1: u32,
	flags2: u32,
	code: *mut Option<ID3DBlob>,
	errors: *mut Option<ID3DBlob>,
) -> HRESULT;

/// What FXC compiles with: the flags wgpu-hal used.
pub(super) const FLAGS: u32 = D3DCOMPILE_ENABLE_STRICTNESS;

/// The loaded compiler.
#[derive(Debug)]
struct Fxc {
	compile: D3DCompile,
}

impl Fxc {
	/// `D3DCompile` of the system's `d3dcompiler_47.dll`.
	fn load() -> Result<Self, String> {
		// SAFETY: a plain library load restricted to the system folder; the
		// module stays loaded for the process (it is never freed).
		let module =
			unsafe { LoadLibraryExW(w!("d3dcompiler_47.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
				.map_err(|e| format!("d3dcompiler_47.dll: {e}"))?;
		// SAFETY: `module` is loaded and the name is a static C string.
		let proc = unsafe { GetProcAddress(module, s!("D3DCompile")) }
			.ok_or_else(|| "d3dcompiler_47.dll has no D3DCompile".to_owned())?;
		// SAFETY: `D3DCompile` has this signature (d3dcompiler.h); the
		// blob out-parameters are nullable interface pointers, which
		// `Option<ID3DBlob>` is.
		let compile =
			unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, D3DCompile>(proc) };
		Ok(Self { compile })
	}

	/// The DXBC of `entry` in `source`, for `profile`.
	fn compile(&self, source: &str, entry: &str, profile: &str) -> Result<Arc<[u8]>, String> {
		let entry = CString::new(entry).map_err(|e| e.to_string())?;
		let profile = CString::new(profile).map_err(|e| e.to_string())?;
		let mut code = None;
		let mut errors = None;
		// SAFETY: the source, entry and profile outlive the call, which
		// reads `len` bytes of the source; no macros or include handler;
		// the out-parameters are valid `Option<ID3DBlob>` slots.
		let result = unsafe {
			(self.compile)(
				source.as_ptr().cast(),
				source.len(),
				PCSTR::null(),
				std::ptr::null(),
				std::ptr::null_mut(),
				PCSTR(entry.as_ptr().cast()),
				PCSTR(profile.as_ptr().cast()),
				FLAGS,
				0,
				&raw mut code,
				&raw mut errors,
			)
		};
		match (result.ok(), code) {
			(Ok(()), Some(code)) => Ok(Arc::from(bytes(&code))),
			(result, _) => {
				let message = errors.as_ref().map_or_else(String::new, |errors| {
					format_errors(&String::from_utf8_lossy(bytes(errors)))
				});
				let code = result.err().map_or_else(String::new, |e| e.to_string());
				Err(format!("FXC: {code} {message}"))
			},
		}
	}
}

/// Keeps every line of FXC's diagnostic blob on one log line, error lines
/// before warnings so a line-oriented log reader sees the failing error even
/// when FXC emitted warnings earlier in the shader.
fn format_errors(raw: &str) -> String {
	let lines: Vec<&str> = raw
		.trim_end_matches('\0')
		.lines()
		.map(str::trim)
		.filter(|line| !line.is_empty())
		.collect();
	let mut ordered = Vec::with_capacity(lines.len());
	for &line in &lines {
		if line.contains(": error ") {
			ordered.push(line);
		}
	}
	for &line in &lines {
		if !line.contains(": error ") {
			ordered.push(line);
		}
	}
	ordered.join(" | ")
}

/// The bytes `blob` holds.
fn bytes(blob: &ID3DBlob) -> &[u8] {
	// SAFETY: a blob owns `GetBufferSize` bytes at `GetBufferPointer` for
	// as long as it lives, which the borrow ties the slice to.
	unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// What tells the system's compiler from another version of it, without
/// loading it: its file's path, size and date.
pub(super) static IDENTITY: LazyLock<String> = LazyLock::new(|| {
	let mut folder = [0_u16; 1024];
	// SAFETY: the call writes at most `folder.len()` UTF-16 units and returns
	// how many (or, past that, how many it needs).
	let len = unsafe { GetSystemDirectoryW(Some(&mut folder)) } as usize;
	let folder = String::from_utf16_lossy(&folder[..len.min(folder.len())]);
	let path = PathBuf::from(folder).join("d3dcompiler_47.dll");
	match std::fs::metadata(&path) {
		Ok(meta) => format!("{} {} {:?}", path.display(), meta.len(), meta.modified().ok()),
		Err(_) => path.display().to_string(),
	}
});

/// One computation that every caller asking for its key while it runs
/// shares, settled with its outcome.
pub(super) type Flight<T> = Arc<OnceLock<Result<T, String>>>;

/// `init`'s outcome for `key`, run once for every caller asking at the same
/// time: a success stays in `flights` for later calls; a failure reaches the
/// callers that shared it and leaves `flights`, so the next call tries again.
pub(super) fn single_flight<K: Eq + Hash, T: Clone>(
	flights: &Mutex<HashMap<K, Flight<T>>>,
	key: K,
	init: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
	let flight = Arc::clone(flights.lock().entry(key).or_default());
	let result = flight.get_or_init(init).clone();
	if result.is_err() {
		flights
			.lock()
			.retain(|_, cached| !Arc::ptr_eq(cached, &flight));
	}
	result
}

static FXC: LazyLock<Result<Fxc, String>> = LazyLock::new(Fxc::load);

/// The DXBC of `entry` in `source` for `profile`, compiled now.
pub(super) fn compile(source: &str, entry: &str, profile: &str) -> Result<Arc<[u8]>, String> {
	let _span = tracing::debug_span!("fxc", entry, profile).entered();
	FXC.as_ref()
		.map_err(Clone::clone)?
		.compile(source, entry, profile)
}

#[cfg(test)]
mod tests {
	use super::format_errors;

	#[test]
	fn fxc_errors_precede_warnings_on_one_line() {
		let blob = concat!(
			"Shader(48,19-31): warning X3556: integer divides may be much slower.\r\n",
			"Shader(130,5-48): error X3500: array reference cannot be used as an l-value\r\n\0"
		);
		let formatted = format_errors(blob);
		assert!(!formatted.contains('\n'));
		assert!(formatted.starts_with("Shader(130,5-48): error X3500:"));
		assert!(formatted.contains("warning X3556:"));
	}
}
