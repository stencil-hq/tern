//! Target-class cfg aliases for build scripts: code writes `#[cfg(desktop)]`
//! instead of spelling `not(any(target_arch = "wasm32", target_os = "ios",
//! target_os = "android", target_env = "ohos"))`.
//!
//! - `wasm`: the web (`target_arch = "wasm32"`).
//! - `native`: every target but the web.
//! - `hosts`: every target but iOS, Android and `HarmonyOS`, the ones where
//!   programs are spawned and sessions hosted (the web included).
//! - `linux_desktop`: Linux excluding the OHOS environment.
//! - `desktop`: `native` and `hosts`: macOS, Windows and Linux.
//!
//! A crate using them lists `stencil-cfg` under `[build-dependencies]` and
//! calls [`emit`] from its build script:
//!
//! ```ignore
//! fn main() {
//! 	stencil_cfg::emit();
//! }
//! ```

use std::env;

/// Declares the target aliases to `check-cfg` and sets those the target has.
pub fn emit() {
	println!("cargo::rustc-check-cfg=cfg(wasm, native, hosts, desktop, linux_desktop)");
	let wasm = is_wasm();
	let hosts = is_hosts();
	let linux = hosts && env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux");
	for (name, on) in [
		("wasm", wasm),
		("native", !wasm),
		("hosts", hosts),
		("desktop", !wasm && hosts),
		("linux_desktop", linux),
	] {
		if on {
			println!("cargo::rustc-cfg={name}");
		}
	}
}

/// Whether the target is the web (`cfg(wasm)`).
#[must_use]
pub fn is_wasm() -> bool {
	env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "wasm32")
}

/// Whether the target is neither iOS, Android nor `HarmonyOS` (`cfg(hosts)`).
#[must_use]
pub fn is_hosts() -> bool {
	env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os != "ios" && os != "android")
		&& !env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "ohos")
}

/// Whether the target is a desktop: neither the web, iOS, Android nor
/// `HarmonyOS` (`cfg(desktop)`).
#[must_use]
pub fn is_desktop() -> bool {
	!is_wasm() && is_hosts()
}
