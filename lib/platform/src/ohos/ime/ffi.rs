use std::ffi::c_void;

pub(super) const NULL_POINTER: i32 = 12_802_000;
pub(super) const VISIBLE_PASSWORD: i32 = 7;
pub(super) const TEXT: i32 = 0;
pub(super) const DONE: i32 = 6;
pub(super) const NEWLINE: i32 = 8;

#[repr(C)]
pub(super) struct TextEditorProxy([u8; 0]);
#[repr(C)]
pub(super) struct TextConfig([u8; 0]);
#[repr(C)]
pub(super) struct CursorInfo([u8; 0]);
#[repr(C)]
pub(super) struct AttachOptions([u8; 0]);
#[repr(C)]
pub(super) struct InputMethodProxy([u8; 0]);

pub(super) type Proxy = *mut TextEditorProxy;
pub(super) type Config = *mut TextConfig;
pub(super) type Cursor = *mut CursorInfo;
pub(super) type Options = *mut AttachOptions;
pub(super) type Keyboard = *mut InputMethodProxy;

#[link(name = "ohinputmethod")]
unsafe extern "C" {
	pub(super) fn OH_TextEditorProxy_Create() -> Proxy;
	pub(super) fn OH_TextEditorProxy_Destroy(proxy: Proxy);
	pub(super) fn OH_AttachOptions_Create(show: bool) -> Options;
	pub(super) fn OH_AttachOptions_Destroy(options: Options);
	pub(super) fn OH_InputMethodController_Attach(
		proxy: Proxy,
		options: Options,
		keyboard: *mut Keyboard,
	) -> i32;
	pub(super) fn OH_InputMethodController_Detach(keyboard: Keyboard) -> i32;
	pub(super) fn OH_InputMethodProxy_ShowKeyboard(keyboard: Keyboard) -> i32;
	pub(super) fn OH_InputMethodProxy_HideKeyboard(keyboard: Keyboard) -> i32;
	pub(super) fn OH_InputMethodProxy_NotifySelectionChange(
		keyboard: Keyboard,
		text: *mut u16,
		len: usize,
		start: i32,
		end: i32,
	) -> i32;
	pub(super) fn OH_InputMethodProxy_NotifyCursorUpdate(keyboard: Keyboard, cursor: Cursor) -> i32;
	pub(super) fn OH_CursorInfo_Create(x: f64, y: f64, w: f64, h: f64) -> Cursor;
	pub(super) fn OH_CursorInfo_Destroy(cursor: Cursor);
	pub(super) fn OH_TextConfig_SetInputType(config: Config, kind: i32) -> i32;
	pub(super) fn OH_TextConfig_SetEnterKeyType(config: Config, kind: i32) -> i32;
	pub(super) fn OH_TextConfig_SetPreviewTextSupport(config: Config, supported: bool) -> i32;
	pub(super) fn OH_TextConfig_SetSelection(config: Config, start: i32, end: i32) -> i32;
}

macro_rules! callbacks {
	($($setter:ident => $callback:ident($($arg:ty),*) $(-> $result:ty)?),+ $(,)?) => {
		#[link(name = "ohinputmethod")]
		unsafe extern "C" {
			$(fn $setter(proxy: Proxy, callback: extern "C" fn(Proxy, $($arg),*) $(-> $result)?) -> i32;)+
		}

		pub(super) unsafe fn register(proxy: Proxy) -> Result<(), i32> {
			// SAFETY: the caller owns this fresh proxy. All callbacks have static lifetime.
			unsafe {
				$(let code = $setter(proxy, super::$callback);
				if code != 0 { return Err(code); })+
			}
			Ok(())
		}
	};
}

callbacks! {
	OH_TextEditorProxy_SetGetTextConfigFunc => config(Config),
	OH_TextEditorProxy_SetInsertTextFunc => insert(*const u16, usize),
	OH_TextEditorProxy_SetDeleteForwardFunc => delete_forward(i32),
	OH_TextEditorProxy_SetDeleteBackwardFunc => delete_backward(i32),
	OH_TextEditorProxy_SetSendKeyboardStatusFunc => status(i32),
	OH_TextEditorProxy_SetSendEnterKeyFunc => enter(i32),
	OH_TextEditorProxy_SetMoveCursorFunc => move_cursor(i32),
	OH_TextEditorProxy_SetHandleSetSelectionFunc => select(i32, i32),
	OH_TextEditorProxy_SetHandleExtendActionFunc => action(i32),
	OH_TextEditorProxy_SetGetLeftTextOfCursorFunc => left(i32, *mut u16, *mut usize),
	OH_TextEditorProxy_SetGetRightTextOfCursorFunc => right(i32, *mut u16, *mut usize),
	OH_TextEditorProxy_SetGetTextIndexAtCursorFunc => index() -> i32,
	OH_TextEditorProxy_SetReceivePrivateCommandFunc => private_command(*mut *mut c_void, usize) -> i32,
	OH_TextEditorProxy_SetSetPreviewTextFunc => preview(*const u16, usize, i32, i32) -> i32,
	OH_TextEditorProxy_SetFinishTextPreviewFunc => finish(),
}
