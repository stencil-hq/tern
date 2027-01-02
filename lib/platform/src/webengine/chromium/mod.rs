//! A Chromium page is a target, not a window. A worker owns each profile's
//! Chrome process and private `DevTools` pipe. Only presentation and native
//! view callbacks run on the main thread. Neither the installer nor Chrome
//! is touched until a view explicitly asks for this engine.

#[cfg(feature = "webview-drive")]
mod drive;
mod input;
mod install;
mod pipe;
mod protocol;
#[cfg(all(test, feature = "webview-drive"))]
mod tests;
mod worker;

use std::{
	cell::{Cell, RefCell},
	path::PathBuf,
	rc::{Rc, Weak},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
};

use dispatch2::DispatchQueue;
use protocol::Session;
use serde_json::json;
use stencil_hash::HashMap;
use worker::{Command, Request};

use super::{
	engine::{self, Frame, Input, Sink},
	webkit::Report,
};
use crate::{Cursor, WebNav, WebProxy, WebSetup, WebStore, WebViewEvent, dispatch::Post as _};
#[cfg(feature = "webview-drive")]
use crate::{WebAnswer, WebCall};

static NEXT: AtomicU64 = AtomicU64::new(1);
thread_local! {
	static PAGES: RefCell<HashMap<u64, Weak<View>>> = RefCell::default();
	static SETUP: Cell<Option<WebSetup>> = const { Cell::new(None) };
}

// A single installer can hold up multiple profile workers, including tabs
// whose Open command is still in a worker's queue.
fn setup(stage: Option<WebSetup>) {
	DispatchQueue::main().post(move || {
		SETUP.set(stage);
		PAGES.with_borrow(|pages| {
			for view in pages.values().filter_map(Weak::upgrade) {
				if view.waiting.get() {
					(view.report)(WebViewEvent::Setup(stage));
				}
			}
		});
	});
}

type CaretReply = Box<dyn FnOnce(Option<String>)>;
pub type Chosen = Box<dyn FnOnce(Vec<PathBuf>)>;
pub type ChooseFiles = Box<dyn Fn(bool, bool, Chosen)>;
struct View {
	waiting:  Cell<bool>,
	report:   Report,
	sink:     Sink,
	cursor:   Box<dyn Fn(Cursor)>,
	caret:    RefCell<Option<CaretReply>>,
	choose:   ChooseFiles,
	requests: Option<flume::WeakSender<Request>>,
}

#[derive(Clone, Default)]
struct Output {
	id:     u64,
	closed: Arc<AtomicBool>,
	#[cfg(all(test, feature = "webview-drive"))]
	events: Option<flume::Sender<WebViewEvent>>,
}

impl Output {
	fn post(&self, f: impl FnOnce(&View) + Send + 'static) {
		let id = self.id;
		DispatchQueue::main().post(move || {
			if let Some(view) = PAGES.with_borrow(|pages| pages.get(&id).and_then(Weak::upgrade)) {
				f(&view);
			}
		});
	}

	fn caret(&self, value: Option<String>) {
		self.post(move |view| {
			if let Some(then) = view.caret.take() {
				then(value);
			}
		});
	}

	fn choose(&self, session: String, request: u64, multiple: bool, directories: bool) {
		let id = self.id;
		self.post(move |view| {
			let Some(tx) = view.requests.clone() else {
				return;
			};
			(view.choose)(
				multiple,
				directories,
				Box::new(move |paths| {
					if let Some(tx) = tx.upgrade() {
						let _ = tx.send((id, Command::Chosen { session, request, paths }));
					}
				}),
			);
		});
	}

	fn report(&self, event: WebViewEvent) {
		#[cfg(all(test, feature = "webview-drive"))]
		if let Some(events) = &self.events {
			events.send(event).unwrap();
			return;
		}
		self.post(move |view| {
			view.waiting.set(false);
			(view.report)(event);
		});
	}
}

pub struct Page {
	output:   Output,
	view:     Rc<View>,
	requests: Result<flume::Sender<Request>, String>,
	#[cfg(feature = "webview-drive")]
	deferred: RefCell<Option<Box<drive::Drive>>>,
}

impl Page {
	pub fn open(
		store: Option<&str>,
		family: Option<&str>,
		proxy: Option<WebProxy<'_>>,
		report: Report,
		sink: Sink,
		cursor: impl Fn(Cursor) + 'static,
		choose: ChooseFiles,
		#[cfg(feature = "webview-drive")] previous: Option<&Self>,
	) -> Self {
		let id = NEXT.fetch_add(1, Ordering::Relaxed);
		let requests = worker::connect(id, store, family, proxy);
		let page = Self::attach(id, requests, report, sink, cursor, choose);
		#[cfg(feature = "webview-drive")]
		if let Some(previous) = previous {
			page.deferred.replace(previous.deferred.take());
		}
		page.begin(None);
		page
	}

	fn attach(
		id: u64,
		requests: Result<flume::Sender<Request>, String>,
		report: Report,
		sink: Sink,
		cursor: impl Fn(Cursor) + 'static,
		choose: ChooseFiles,
	) -> Self {
		let view = Rc::new(View {
			waiting: Cell::new(true),
			report,
			sink,
			cursor: Box::new(cursor),
			caret: RefCell::default(),
			choose,
			requests: requests.as_ref().ok().map(flume::Sender::downgrade),
		});
		PAGES.with_borrow_mut(|pages| pages.insert(id, Rc::downgrade(&view)));
		let output = Output { id, ..Output::default() };
		if requests.is_ok()
			&& let Some(stage) = SETUP.get()
		{
			(view.report)(WebViewEvent::Setup(Some(stage)));
		}
		Self {
			output,
			view,
			requests,
			#[cfg(feature = "webview-drive")]
			deferred: RefCell::default(),
		}
	}

	fn begin(&self, inspect: Option<u64>) {
		self.send(Command::Open {
			output: self.output.clone(),
			inspect,
			#[cfg(feature = "webview-drive")]
			policy: if self.requests.is_ok() {
				self.deferred.take()
			} else {
				None
			},
		});
	}

	fn send(&self, command: Command) {
		let (command, why) = match &self.requests {
			Ok(tx) => match tx.send((self.output.id, command)) {
				Ok(()) => return,
				Err(flume::SendError((_, command))) => {
					(command, stencil_i18n::tr!("webview.chromium_unavailable").into_owned())
				},
			},
			Err(why) => (command, why.clone()),
		};
		match command {
			Command::Open { inspect: Some(_), .. } | Command::Load(_) | Command::Navigate(_) => {
				self.output.report(WebViewEvent::Failed(why));
			},
			Command::Caret(_) => {
				if let Some(then) = self.view.caret.take() {
					then(None);
				}
			},
			_ => {},
		}
	}

	/// No worker received the open. A new navigation must reacquire the
	/// profile (for instance, once its previous proxy is no longer in use).
	pub fn disconnected(&self) -> bool {
		!matches!(&self.requests, Ok(tx) if !tx.is_disconnected())
	}

	pub fn load(&self, url: &str) {
		self.send(Command::Load(url.to_owned()));
	}

	pub fn go(&self, nav: WebNav) {
		self.send(Command::Navigate(nav));
	}

	pub fn resize(&self, width: u32, height: u32, scale: f64) {
		self.send(Command::Size(width, height, scale));
	}

	pub fn set_visible(&self, visible: bool) {
		self.send(Command::Visible(visible));
	}

	pub fn set_focused(&self, focused: bool) {
		self.send(Command::Focus(focused));
	}

	pub fn set_muted(&self, muted: bool) {
		self.send(Command::Mute(muted));
	}

	pub fn input(&self, input: &Input) {
		self.send(Command::Input(input.clone()));
	}

	pub fn commit(&self, text: &str) {
		self.send(Command::Dispatch("Input.insertText", json!({"text":text})));
	}

	pub fn edit(&self, action: &'static str) {
		self.send(Command::Dispatch(
			"Input.dispatchKeyEvent",
			json!({"type":"rawKeyDown", "commands":[action]}),
		));
	}

	pub fn eval_text(&self, body: &'static str, then: impl FnOnce(Option<String>) + 'static) {
		if self.view.caret.replace(Some(Box::new(then))).is_none() {
			self.send(Command::Caret(body));
		}
	}

	pub fn inspector(&self) -> Inspected {
		Inspected { parent: self.output.id, requests: self.requests.clone() }
	}

	#[cfg(feature = "webview-drive")]
	pub fn call(&self, call: u64, op: WebCall) -> Option<Result<WebAnswer, String>> {
		match &self.requests {
			Ok(tx) => tx
				.send((self.output.id, Command::Call(call, op)))
				.err()
				.map(|_| Err(stencil_i18n::tr!("webview.chromium_unavailable").into_owned())),
			Err(why) => Some(
				self
					.deferred
					.borrow_mut()
					.get_or_insert_with(Box::default)
					.configure_detached(op)
					.map_err(|_| why.clone()),
			),
		}
	}
}

impl Drop for Page {
	fn drop(&mut self) {
		self.output.closed.store(true, Ordering::Release);
		let _ = PAGES.try_with(|pages| pages.borrow_mut().remove(&self.output.id));
		self.send(Command::Close);
	}
}

/// The inspected target and its inspector must be in the same process.
pub struct Inspected {
	parent:   u64,
	requests: Result<flume::Sender<Request>, String>,
}
impl Inspected {
	pub fn page(
		self,
		report: Report,
		sink: Sink,
		cursor: impl Fn(Cursor) + 'static,
		choose: ChooseFiles,
	) -> Page {
		let page = Page::attach(
			NEXT.fetch_add(1, Ordering::Relaxed),
			self.requests,
			report,
			sink,
			cursor,
			choose,
		);
		page.begin(Some(self.parent));
		page
	}
}

/// Erase even an inactive profile without installing or launching Chrome.
pub fn clear(store: WebStore<'_>) {
	if let Some(dir) = engine::store_dir(store) {
		worker::clear(&dir);
	}
}
