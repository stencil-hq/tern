//! GPUs that hung while an app drew, kept so its later starts draw without
//! them ([`HungGpus`]).
//!
//! The record is `gpu.json` in a directory the app names (its state
//! directory): `{"hung": ["<adapter name>", …]}`, oldest first. The app opens
//! its next windows on [`HungGpus::auto`] (`#[app(gpu_options)]`), the
//! system's pick without them, and a settings page may list them
//! ([`HungGpus::names`]) and forget them ([`HungGpus::forget`]). The CPU
//! renderer is never recorded. An unreadable file reads as empty and a
//! failed write is logged and ignored.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use stencil_ui::gfx::{GpuChoice, GpuInfo};

use crate::GpuPolicy;

/// The file in the app's directory naming the GPUs that hung.
const FILE: &str = "gpu.json";

/// The GPUs that hung, as one window knows them: read from the record as
/// its device opens and written through as more hang. As a [`GpuPolicy`]
/// it records every hang.
#[derive(Debug, Default)]
pub struct HungGpus {
	/// The directory `gpu.json` lives in; `None` keeps the record in memory
	/// (headless sessions, no state directory).
	dir:  Option<PathBuf>,
	/// The GPUs recorded as hung, oldest first.
	hung: Vec<String>,
}

impl HungGpus {
	/// The record in `dir`; `None` keeps it in memory only.
	pub fn open(dir: Option<PathBuf>) -> Self {
		let hung = Self::recorded(dir.as_deref());
		Self { dir, hung }
	}

	/// The device to open on automatic: the system's pick without the GPUs
	/// recorded in `dir`.
	pub fn auto(dir: Option<&Path>) -> GpuChoice {
		GpuChoice::Auto { avoid: Self::recorded(dir) }
	}

	/// Adapter names recorded after a hang, excluding suspected startup
	/// failures.
	pub fn recorded(dir: Option<&Path>) -> Vec<String> {
		dir.map_or_default(read)
	}

	/// The adapter names recorded as hung, oldest first.
	pub fn names(&self) -> &[String] {
		&self.hung
	}

	/// Records the device `info` names as hung unless it is the CPU renderer
	/// or already known; returns whether it is new. Other windows' records
	/// in the file are kept; a failed write is logged and still counts.
	pub fn record(&mut self, info: &GpuInfo) -> bool {
		if info.cpu || self.hung.contains(&info.name) {
			return false;
		}
		if let Some(dir) = &self.dir {
			let mut saved = read(dir);
			if !saved.contains(&info.name) {
				saved.push(info.name.clone());
				write(dir, &saved);
			}
		}
		self.hung.push(info.name.clone());
		true
	}

	/// Forgets every GPU recorded as hung: automatic tries them again from
	/// the next start.
	pub fn forget(&mut self) {
		self.hung.clear();
		let Some(dir) = &self.dir else {
			return;
		};
		let path = dir.join(FILE);
		match std::fs::remove_file(&path) {
			Ok(()) => {},
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
			Err(error) => {
				tracing::warn!(path = %path.display(), %error, "cannot forget the hung GPUs");
			},
		}
	}
}

impl GpuPolicy for HungGpus {
	fn hung(&mut self, info: &GpuInfo, hangs: u64) {
		tracing::warn!(gpu = %info, hangs, "the gpu stopped responding");
		self.record(info);
	}
}

/// The GPUs `gpu.json` in `dir` names; none when it is missing or
/// unreadable.
fn read(dir: &Path) -> Vec<String> {
	let path = dir.join(FILE);
	let text = match std::fs::read(&path) {
		Ok(text) => text,
		Err(error) => {
			if error.kind() != std::io::ErrorKind::NotFound {
				tracing::warn!(path = %path.display(), %error, "cannot read the hung GPUs");
			}
			return Vec::new();
		},
	};
	let parsed = serde_json::from_slice::<Value>(&text)
		.map_err(|e| e.to_string())
		.and_then(|v| match v.get("hung") {
			None | Some(Value::Null) => Ok(Vec::new()),
			Some(Value::Array(names)) => names
				.iter()
				.map(|n| {
					n.as_str()
						.map(str::to_owned)
						.ok_or_else(|| stencil_i18n::tr!("hung_gpu.invalid_name").into_owned())
				})
				.collect(),
			Some(_) => Err(stencil_i18n::tr!("hung_gpu.invalid_list").into_owned()),
		});
	match parsed {
		Ok(hung) => hung,
		Err(error) => {
			tracing::warn!(path = %path.display(), %error, "cannot parse the hung GPUs");
			Vec::new()
		},
	}
}

/// Writes `hung` to `dir`'s `gpu.json`, logging a failure.
fn write(dir: &Path, hung: &[String]) {
	let path = dir.join(FILE);
	let result = serde_json::to_vec_pretty(&json!({ "hung": hung }))
		.map_err(std::io::Error::other)
		.and_then(|json| std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, json)));
	if let Err(error) = result {
		tracing::warn!(path = %path.display(), %error, "cannot record the hung GPU");
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn gpu(name: &str, cpu: bool) -> GpuInfo {
		GpuInfo {
			name: name.to_owned(),
			backend: if cpu { "Vulkan" } else { "Metal" },
			driver: String::new(),
			software: cpu,
			cpu,
			cpu_missing: false,
		}
	}

	#[test]
	fn hangs_are_recorded_once_and_read_back_until_forgotten() {
		let tmp = tempfile::tempdir().unwrap();
		// The state directory may not exist yet.
		let dir = tmp.path().join("state");
		let mut gpus = HungGpus::open(Some(dir.clone()));
		assert!(gpus.names().is_empty());
		assert_eq!(HungGpus::auto(Some(&dir)), GpuChoice::default());
		assert!(gpus.record(&gpu("AMD Radeon Pro 5500M", false)));
		assert!(gpus.record(&gpu("Intel UHD Graphics 630", false)));
		assert!(!gpus.record(&gpu("AMD Radeon Pro 5500M", false)));
		// The CPU renderer is never avoided.
		assert!(!gpus.record(&gpu("llvmpipe (LLVM 19.1.7, 256 bits)", true)));
		assert_eq!(read(&dir), ["AMD Radeon Pro 5500M", "Intel UHD Graphics 630"]);
		assert_eq!(gpus.names(), ["AMD Radeon Pro 5500M", "Intel UHD Graphics 630"]);
		assert_eq!(HungGpus::auto(Some(&dir)), GpuChoice::Auto {
			avoid: vec![String::from("AMD Radeon Pro 5500M"), String::from("Intel UHD Graphics 630")],
		});
		let saved: Value = serde_json::from_slice(&std::fs::read(dir.join(FILE)).unwrap()).unwrap();
		assert_eq!(saved, json!({"hung": ["AMD Radeon Pro 5500M", "Intel UHD Graphics 630"]}));
		// Another window opened before the hangs reads them as it opens.
		assert_eq!(HungGpus::open(Some(dir.clone())).names(), gpus.names());
		gpus.forget();
		assert!(read(&dir).is_empty());
		assert!(gpus.names().is_empty());
		// Forgetting nothing is fine.
		gpus.forget();
	}

	#[test]
	fn a_corrupt_record_reads_as_empty_and_is_replaced() {
		let tmp = tempfile::tempdir().unwrap();
		std::fs::write(tmp.path().join(FILE), b"{\"hung\": [1,").unwrap();
		let mut gpus = HungGpus::open(Some(tmp.path().to_owned()));
		assert!(gpus.names().is_empty());
		assert!(gpus.record(&gpu("AMD Radeon Pro 5500M", false)));
		assert_eq!(read(tmp.path()), ["AMD Radeon Pro 5500M"]);
	}

	#[test]
	fn without_a_directory_the_record_stays_in_memory() {
		let mut gpus = HungGpus::open(None);
		assert!(gpus.record(&gpu("AMD Radeon Pro 5500M", false)));
		assert_eq!(gpus.names(), ["AMD Radeon Pro 5500M"]);
		assert_eq!(HungGpus::auto(None), GpuChoice::default());
	}
}
