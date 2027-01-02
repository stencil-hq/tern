//! The system pickers on Android: an [`OpenDialog`](crate::OpenDialog)
//! opens the one its [`source`](crate::OpenDialog::source) names, none of
//! which needs a storage permission. The photo library is the system's
//! photo picker (`MediaStore.ACTION_PICK_IMAGES` from Android 13, else the
//! image chooser); the camera is the system's camera app
//! (`MediaStore.ACTION_IMAGE_CAPTURE`), which writes its one picture to a
//! file in the app's cache that `StencilCaptureProvider` lends it; files
//! are the document picker's (`Intent.ACTION_OPEN_DOCUMENT`). The activity
//! reads what was chosen off its UI thread and hands it back
//! (`nativePicked`); the native loop answers the dialog with it as blobs. A
//! photo of a type programs don't read (HEIC) comes re-encoded as JPEG, the
//! camera's picture as a JPEG with its pixels upright, and documents as
//! they are. File-backed document picks and exports instead stream through
//! files on a worker, without bringing their contents across JNI.

use std::{
	ffi::c_void,
	path::{Path, PathBuf},
	sync::{Arc, OnceLock},
};

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{
	EnvUnowned, JavaVM, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JByteArray, JClass, JObject, JObjectArray, JString, JValue},
	sys::{jboolean, jlong, jstring},
};
use stencil_filetype::clipboard::{PICTURE_HEAD, sniff_picture};

use super::ime::on_ui_thread;
use crate::{Blob, DialogId, DialogResult, OpenDialog, PickSource, StagedFiles};

/// Java callbacks only enqueue what was picked; the native loop delivers it.
struct Bridge {
	picked: flume::Sender<(DialogId, DialogResult)>,
	wake:   AndroidAppWaker,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

/// What the system pickers answered with, by request.
pub(super) struct Picker {
	receiver: flume::Receiver<(DialogId, DialogResult)>,
}

impl Picker {
	/// Registers the native callback on the activity subclass the APK loads.
	pub fn new(activity: &AndroidApp) -> jni::errors::Result<Self> {
		let (picked, receiver) = flume::unbounded();
		// SAFETY: the activity owns the VM for the process's lifetime.
		let vm = unsafe { JavaVM::from_raw(activity.vm_as_ptr().cast()) };
		vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns this global reference; this
			// borrow neither deletes it nor escapes the attachment.
			let object = unsafe { JObject::from_raw(env, activity.activity_as_ptr().cast()) };
			let class = env.get_object_class(&object)?;
			// SAFETY: these static StencilActivity methods have the declared
			// JNI argument and return types.
			unsafe {
				env.register_native_methods(class, &[
					NativeMethod::from_raw_parts(
						jni_str!("nativePicked"),
						jni_str!("(J[Ljava/lang/String;[Ljava/lang/String;[[B)V"),
						native_picked as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeStagedOpen"),
						jni_str!("(JLjava/lang/String;[Ljava/lang/String;Ljava/lang/String;)V"),
						native_staged_open as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeExported"),
						jni_str!("(JZLjava/lang/String;)V"),
						native_exported as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativePictureType"),
						jni_str!("([B)Ljava/lang/String;"),
						native_picture_type as *mut c_void,
					),
				])?;
			}
			Ok(())
		})?;
		assert!(
			BRIDGE
				.set(Bridge { picked, wake: activity.create_waker() })
				.is_ok(),
			"only one NativeActivity may open the system pickers"
		);
		Ok(Self { receiver })
	}

	/// The next request answered, with what was picked (nothing: canceled).
	pub fn next(&self) -> Option<(DialogId, DialogResult)> {
		self.receiver.try_recv().ok()
	}
}

/// Opens the picker of `dialog`'s source for request `id`: several items
/// when the dialog allows (the camera takes one picture), the document
/// picker listing the types its filters name. [`Picker::next`] answers it.
pub(super) fn open(activity: &AndroidApp, id: DialogId, dialog: &OpenDialog) {
	let Ok(request) = jlong::try_from(id.0) else {
		return;
	};
	let multiple = dialog.multiple;
	match dialog.source {
		PickSource::Photos => {
			let name = stencil_i18n::tr!("dialog.android_photo");
			on_ui_thread(activity, "show the photo picker", move |env, activity| {
				let name = env.new_string(name.as_ref())?;
				env.call_method(
					activity,
					jni_str!("pickPhotos"),
					jni_sig!("(JZLjava/lang/String;)V"),
					&[JValue::Long(request), JValue::Bool(multiple), JValue::Object(&name)],
				)?;
				Ok(())
			});
		},
		PickSource::Camera => {
			let name = stencil_i18n::tr!("dialog.camera_photo");
			on_ui_thread(activity, "open the camera app", move |env, activity| {
				let name = env.new_string(name.as_ref())?;
				env.call_method(
					activity,
					jni_str!("takePhoto"),
					jni_sig!("(JLjava/lang/String;)V"),
					&[JValue::Long(request), JValue::Object(&name)],
				)?;
				Ok(())
			});
		},
		PickSource::Files => {
			let extensions: Vec<String> = dialog
				.filters
				.iter()
				.flat_map(|filter| filter.extensions.iter().cloned())
				.collect();
			let name = stencil_i18n::tr!("dialog.android_document");
			let file_backed = dialog.file_backed;
			on_ui_thread(activity, "show the document picker", move |env, activity| {
				let opened = (|| -> jni::errors::Result<()> {
					let name = env.new_string(name.as_ref())?;
					let length = i32::try_from(extensions.len()).unwrap_or(i32::MAX);
					let types =
						env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
					for (index, extension) in extensions.iter().enumerate() {
						let extension = env.new_string(extension)?;
						types.set_element(env, index, &extension)?;
					}
					env.call_method(
						activity,
						jni_str!("pickDocuments"),
						jni_sig!("(JZZ[Ljava/lang/String;Ljava/lang/String;)V"),
						&[
							JValue::Long(request),
							JValue::Bool(multiple),
							JValue::Bool(file_backed),
							JValue::Object(&types),
							JValue::Object(&name),
						],
					)?;
					Ok(())
				})();
				if let Err(error) = &opened
					&& file_backed
				{
					answer(id, DialogResult::StagedOpen(Err(error.to_string())));
				}
				opened
			});
		},
	}
}

/// Shows the document creator for a source file retained by the caller.
pub(super) fn export(activity: &AndroidApp, id: DialogId, path: &Path) {
	let Ok(request) = jlong::try_from(id.0) else {
		return;
	};
	let Some(path) = path.to_str().map(str::to_owned) else {
		answer(id, DialogResult::Written(Err("The source path is not valid UTF-8".into())));
		return;
	};
	on_ui_thread(activity, "show the document creator", move |env, activity| {
		let opened = (|| -> jni::errors::Result<()> {
			let path = env.new_string(path)?;
			env.call_method(activity, jni_str!("exportFile"), jni_sig!("(JLjava/lang/String;)V"), &[
				JValue::Long(request),
				JValue::Object(&path),
			])?;
			Ok(())
		})();
		if let Err(error) = &opened {
			answer(id, DialogResult::Written(Err(error.to_string())));
		}
		opened
	});
}

fn answer(id: DialogId, result: DialogResult) {
	if let Some(bridge) = BRIDGE.get()
		&& bridge.picked.send((id, result)).is_ok()
	{
		bridge.wake.wake();
	}
}

extern "system" fn native_staged_open<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	id: jlong,
	dir: JString<'local>,
	paths: JObjectArray<'local, JString<'local>>,
	error: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let result = if !error.is_null() {
			DialogResult::StagedOpen(Err(error.mutf8_chars(env)?.to_str().into_owned()))
		} else if dir.is_null() {
			DialogResult::Open { files: Vec::new(), blobs: Vec::new() }
		} else {
			let dir = PathBuf::from(&*dir.mutf8_chars(env)?.to_str());
			let count = paths.len(env)?;
			let mut files = Vec::with_capacity(count);
			for at in 0..count {
				files.push(env.with_local_frame(4, |env| -> jni::errors::Result<PathBuf> {
					let path = paths.get_element(env, at)?;
					Ok(PathBuf::from(&*path.mutf8_chars(env)?.to_str()))
				})?);
			}
			DialogResult::StagedOpen(Ok(StagedFiles::new(dir, files)))
		};
		answer(DialogId(u64::try_from(id).unwrap_or_default()), result);
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

extern "system" fn native_exported<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	id: jlong,
	written: jboolean,
	error: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let result = if error.is_null() {
			Ok(written)
		} else {
			Err(error.mutf8_chars(env)?.to_str().into_owned())
		};
		answer(DialogId(u64::try_from(id).unwrap_or_default()), DialogResult::Written(result));
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// The picked picture's original encoding when chat can take it as-is.
extern "system" fn native_picture_type<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	bytes: JByteArray<'local>,
) -> jstring {
	env.with_env(|env| -> jni::errors::Result<jstring> {
		let mut head = [0u8; PICTURE_HEAD];
		let n = bytes.len(env)?.min(PICTURE_HEAD);
		bytes.get_region(env, 0, bytemuck::cast_slice_mut(&mut head[..n]))?;
		match sniff_picture(&head[..n]) {
			Some(kind) => Ok(env.new_string(kind.mime())?.into_raw()),
			None => Ok(std::ptr::null_mut()),
		}
	})
	.resolve::<ThrowRuntimeExAndDefault>()
}

/// Called only by StencilActivity.nativePicked, on the thread that read
/// what was picked (the UI thread when that is nothing): request `id`'s
/// items, each its name, MIME type and bytes (empty arrays: canceled).
/// `EnvUnowned` catches Rust panics before they could unwind through the JVM.
extern "system" fn native_picked<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	id: jlong,
	names: JObjectArray<'local, JString<'local>>,
	mimes: JObjectArray<'local, JString<'local>>,
	data: JObjectArray<'local, JByteArray<'local>>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let count = data.len(env)?;
		let mut blobs = Vec::with_capacity(count);
		for at in 0..count {
			let name = names.get_element(env, at)?;
			let name = name.mutf8_chars(env)?.to_str().into_owned();
			let mime = mimes.get_element(env, at)?;
			let mime = mime.mutf8_chars(env)?.to_str().into_owned();
			let bytes = data.get_element(env, at)?;
			let bytes = env.convert_byte_array(&bytes)?;
			blobs.push(Blob { name, mime, bytes: Arc::from(bytes) });
		}
		let id = DialogId(u64::try_from(id).unwrap_or_default());
		tracing::debug!(id = id.0, chosen = blobs.len(), "system picker answered");
		answer(id, DialogResult::Open { files: Vec::new(), blobs });
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}
