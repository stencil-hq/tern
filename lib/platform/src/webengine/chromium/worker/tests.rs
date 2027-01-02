//! Exercise the profile's command/event loop against real, disposable targets.
use std::time::{Duration, Instant};

use super::*;
use crate::{WebAnswer, WebCall, WebPageEvent, WebScript, WebWorld};

#[track_caller]
fn until(
	profile: &mut Profile<'_>,
	events: &flume::Receiver<Event>,
	mut accept: impl FnMut(Event) -> bool,
) -> bool {
	let mut beforeunload = false;
	let deadline = Instant::now() + Duration::from_secs(10);
	let caller = std::panic::Location::caller();
	loop {
		while let Ok(event) = events.try_recv() {
			if accept(event) {
				return beforeunload;
			}
		}
		beforeunload |= pump(profile, deadline, caller).1;
	}
}

fn pump(
	profile: &mut Profile<'_>,
	deadline: Instant,
	caller: &std::panic::Location<'_>,
) -> (Option<u64>, bool) {
	let client = profile.client.as_mut().unwrap();
	let message = client.pending.pop_front().unwrap_or_else(|| {
		match client
			.incoming
			.recv_deadline(deadline)
			.unwrap_or_else(|error| panic!("waiting for the event at {caller}: {error}"))
		{
			Incoming::Message(message) => message,
			Incoming::Closed(why) => panic!("{why}"),
		}
	});
	let beforeunload = message["method"] == "Page.javascriptDialogOpening"
		&& message["params"]["type"] == "beforeunload";
	let id = message["id"].as_u64();
	profile.message(message).unwrap();
	(id, beforeunload)
}

fn eval(id: u64, function: &str) -> Command {
	Command::Call(id, WebCall::Eval {
		function: function.into(),
		args:     "[]".into(),
		frame:    None,
		world:    WebWorld::Page,
	})
}

/// A loopback HTTP page in the file fixture runs in its own renderer.
fn child_frame() -> (String, std::thread::JoinHandle<()>) {
	use std::{
		io::{BufRead as _, BufReader},
		net::TcpListener,
	};

	let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
	let url = format!("http://{}/child", listener.local_addr().unwrap());
	let server = Builder::new("child-frame", Qos::User).spawn(move || {
		let (mut stream, _) = listener.accept().unwrap();
		stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
		let mut request = BufReader::new(&stream).lines();
		assert!(request.next().unwrap().unwrap().starts_with("GET /child "));
		for line in request {
			if line.unwrap().is_empty() { break; }
		}
		stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
			<input type=file multiple><select><option>A<option>B</select>\
			<script>window.first = window.installed; window.webkit?.messageHandlers.stencilFrame.postMessage('child')</script>").unwrap();
	}).unwrap();
	(url, server)
}

fn click_upload(profile: &mut Profile<'_>) {
	let session = &profile.tabs[&2].drive.children[0].target.session;
	profile
		.client
		.as_mut()
		.unwrap()
		.post(
			Some(session),
			"Runtime.evaluate",
			json!({"expression":"document.querySelector('input').click()", "userGesture":true}),
		)
		.unwrap();
}

/// A regular page has never received a `WebCall`. Use CDP only as a test
/// controller to click the input and read the selection, not to arm it.
fn undriven_upload(profile: &mut Profile<'_>, events: &flume::Receiver<Event>, dir: &Path) {
	let (url, server) = child_frame();
	let file = dir.join("iframe.html");
	std::fs::write(&file, format!("<iframe src='{url}'></iframe>")).unwrap();
	profile
		.command((2, Command::Load(url::Url::from_file_path(&file).unwrap().into())))
		.unwrap();
	until(profile, events, |e| matches!(e, Event::Progress(1.0)));
	server.join().unwrap();
	click_upload(profile);
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let describing = profile.tabs[&2].chooser.as_ref().map(|c| c.request);
		let (id, _) = pump(profile, deadline, std::panic::Location::caller());
		if id.is_some() && id == describing {
			break;
		}
	}
	let chooser = profile.tabs[&2]
		.chooser
		.as_ref()
		.expect("native picker requested");
	assert_eq!(chooser.session, profile.tabs[&2].drive.children[0].target.session);
	assert!(!chooser.driven && chooser.multiple);
	profile
		.command((2, Command::Chosen {
			session: chooser.session.clone(),
			request: chooser.request,
			paths:   vec![file],
		}))
		.unwrap();
	let target = &profile.tabs[&2].drive.children[0].target;
	let mut cdp = Session { client: profile.client.as_mut().unwrap(), target, focused: false };
	let result = cdp
		.send(
			"Runtime.evaluate",
			json!({"expression":"document.querySelector('input').files[0].name"}),
		)
		.unwrap();
	assert_eq!(result["result"]["value"], "iframe.html");
}

fn cross_site_frame(profile: &mut Profile<'_>, events: &flume::Receiver<Event>) {
	let (url, server) = child_frame();
	let scripts = vec![WebScript {
		source:     "window.installed = document.readyState".into(),
		world:      WebWorld::Page,
		all_frames: true,
		at_end:     false,
	}];
	profile
		.command((2, Command::Call(20, WebCall::Scripts(scripts))))
		.unwrap();
	profile
		.command((
			2,
			eval(
				21,
				&format!(
					"() => {{const f = document.createElement('iframe'); f.src = '{url}'; \
					 document.body.append(f);}}"
				),
			),
		))
		.unwrap();
	until(
		profile,
		events,
		|e| matches!(e, Event::Page(WebPageEvent::Frame { name, main: false, url: child }) if name == "child" && child == url),
	);
	server.join().unwrap();
	let named = |function: &str| WebCall::Eval {
		function: function.into(),
		args:     "[]".into(),
		frame:    Some("child".into()),
		world:    WebWorld::Page,
	};
	profile
		.command((2, Command::Call(22, named("() => window.first"))))
		.unwrap();
	until(
		profile,
		events,
		|e| matches!(e, Event::Answer { call: 22, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""loading""#),
	);
	let call = |profile: &mut Profile<'_>, id, op| {
		profile.command((2, Command::Call(id, op))).unwrap();
	};
	let check = |profile: &mut Profile<'_>, id, function, expected: &str| {
		call(profile, id, named(function));
		until(profile, events, |e| {
			let Event::Answer { call, result } = e else {
				return false;
			};
			if call != id {
				return false;
			}
			let WebAnswer::Value(text) = result.unwrap() else {
				panic!("not a value: {function}")
			};
			assert_eq!(text.as_deref(), Some(expected), "{function}");
			true
		});
	};
	let settings = "() => [navigator.userAgent === 'Changed', matchMedia('print').matches, \
	                matchMedia('(prefers-color-scheme: dark)').matches]";
	call(profile, 25, WebCall::Agent(Some("Changed".into())));
	call(profile, 26, WebCall::Appearance(Some(true)));
	call(profile, 27, WebCall::Media(Some("print".into())));
	check(profile, 28, settings, "[true,true,true]");
	call(profile, 29, WebCall::Agent(None));
	call(profile, 30, WebCall::Appearance(Some(false)));
	call(profile, 31, WebCall::Media(None));
	check(profile, 32, settings, "[false,false,false]");
	check(
		profile,
		41,
		"() => getComputedStyle(document.querySelector('select')).appearance",
		r#""base-select""#,
	);

	call(profile, 33, WebCall::Dialogs(true));
	let choose = |profile: &mut Profile<'_>| {
		click_upload(profile);
		until(profile, events, |e| {
			matches!(e, Event::Page(WebPageEvent::Chooser { multiple: true, directories: false }))
		});
	};
	let dir = tempfile::tempdir().unwrap();
	let file = dir.path().join("child.txt");
	std::fs::write(&file, "selected").unwrap();
	choose(profile);
	call(profile, 34, WebCall::Files(Some(vec![file])));
	let selection = "() => document.querySelector('input').files[0]?.name";
	check(profile, 35, selection, r#""child.txt""#);
	choose(profile);
	call(profile, 36, WebCall::Files(None));
	check(profile, 37, selection, r#""child.txt""#);
	choose(profile);
	let child = profile.tabs[&2].drive.children[0].target.session.clone();
	profile
		.message(json!({
			"sessionId":child,"method":"Runtime.bindingCalled",
			"params":{"name":"__stencilView","executionContextId":800,"payload":"{\"picker\":true}"},
		}))
		.unwrap();
	let main = profile.tabs[&2].target.as_ref().unwrap().session.clone();
	profile.message(json!({
		"sessionId":main,"method":"Runtime.executionContextDestroyed","params":{"executionContextId":800},
	})).unwrap();
	assert_eq!(profile.tabs[&2].picker, Some((child, 800)));
	profile
		.command((2, eval(23, "() => document.querySelector('iframe').remove()")))
		.unwrap();
	// Release scripts while the frame's detach is still in flight.
	call(profile, 40, WebCall::Scripts(Vec::new()));
	let mut removed = false;
	let mut closed = false;
	let mut reset = false;
	until(profile, events, |e| {
		match e {
			Event::Answer { call: 23, result: Ok(_) } => removed = true,
			Event::Page(WebPageEvent::ChooserClosed) => closed = true,
			Event::Answer { call: 40, result } => {
				result.unwrap();
				reset = true;
			},
			_ => {},
		}
		removed && closed && reset
	});
	call(profile, 24, named("() => window.first"));
	until(profile, events, |e| matches!(e, Event::Answer { call: 24, result: Err(_) }));
	call(profile, 38, WebCall::Files(None));
	until(profile, events, |e| matches!(e, Event::Answer { call: 38, result: Err(_) }));
	assert_eq!(profile.tabs[&2].picker, None);
}

#[test]
#[ignore = "downloads Chrome for Testing on first use"]
fn real_worker_delivers_input_dialogs_and_navigation_across_target_replacement() {
	let dir = tempfile::tempdir().unwrap();
	let cache = std::env::var_os("STENCIL_TEST_CHROME_CACHE")
		.map_or_else(|| dir.path().join("cache"), std::path::PathBuf::from);
	let (exe, _lease) = install::install_in(&cache).unwrap();
	let page = dir.path().join("page.html");
	std::fs::write(
		&page,
		"<!doctype html><input><a href='missing.html'>missing</a><input type=file multiple \
		 onchange=\"window.accepted=confirm('upload?')\" \
		 style='position:absolute;top:80px;left:0'><input type=file webkitdirectory \
		 style='position:absolute;top:120px;left:0'>",
	)
	.unwrap();
	let url = url::Url::from_file_path(&page).unwrap();
	let store = dir.path().join("profile");
	let mut profile = Profile {
		dir:     Ok(&store),
		private: false,
		proxy:   None,
		lock:    None,
		client:  Some(Client::new(&exe, &store, None, false).unwrap()),
		tabs:    HashMap::default(),
	};
	let (tx, events) = flume::unbounded();
	let output = Output { events: Some(tx), ..Output::default() };
	// Policy received while the profile was unavailable must be installed
	// before the first navigation, like a replacement after a crash.
	let mut policy = Box::<super::super::drive::Drive>::default();
	policy.configure_detached(WebCall::Dialogs(true)).unwrap();
	policy
		.configure_detached(WebCall::Scripts(vec![WebScript {
			source:     "window.installed = 'before load';".into(),
			world:      WebWorld::Page,
			all_frames: false,
			at_end:     false,
		}]))
		.unwrap();
	profile
		.command((1, Command::Open { output, inspect: None, policy: Some(policy) }))
		.unwrap();
	let send = |profile: &mut Profile<'_>, command| profile.command((1, command)).unwrap();
	send(&mut profile, Command::Visible(false));
	send(&mut profile, Command::Mute(true));
	let loaded = |e| matches!(e, Event::Page(WebPageEvent::Loaded(page)) if page == url.as_str());
	send(&mut profile, Command::Load(url.to_string()));
	until(&mut profile, &events, loaded);
	// A child frame can go away while its picker owns presentation.
	let session = profile.tabs[&1].target.as_ref().unwrap().session.clone();
	let mut event = |method, params| {
		profile
			.message(json!({
				"sessionId":session, "method":method, "params":params,
			}))
			.unwrap();
	};
	event(
		"Runtime.bindingCalled",
		json!({
			"name":"__stencilView","executionContextId":800,"payload":"{\"picker\":true}",
		}),
	);
	event("Runtime.executionContextDestroyed", json!({"executionContextId":801}));
	assert_eq!(profile.tabs[&1].picker, Some((session.clone(), 800)));
	profile.message(json!({
		"sessionId":session,"method":"Runtime.executionContextDestroyed","params":{"executionContextId":800},
	})).unwrap();
	assert_eq!(profile.tabs[&1].picker, None);
	for (y, directory) in [(90, false), (130, true)] {
		for kind in ["mousePressed", "mouseReleased"] {
			send(
				&mut profile,
				Command::Dispatch(
					"Input.dispatchMouseEvent",
					json!({"type":kind, "x":12, "y":y, "button":"left", "clickCount":1}),
				),
			);
		}
		until(&mut profile, &events, |event| {
			let Event::Page(WebPageEvent::Chooser { multiple, directories }) = event else {
				return false;
			};
			assert_eq!(directories, directory);
			assert!(directory || multiple);
			true
		});
		if directory {
			send(&mut profile, Command::Call(y, WebCall::Files(None)));
		} else {
			send(&mut profile, Command::Call(y, WebCall::Files(Some(vec![page.clone()]))));
			let mut assigned = false;
			let mut prompted = false;
			until(&mut profile, &events, |e| {
				match e {
					Event::Answer { call, result } if call == y => {
						result.unwrap();
						assigned = true;
					},
					Event::Page(WebPageEvent::Dialog { .. }) => prompted = true,
					_ => {},
				}
				prompted
			});
			send(&mut profile, Command::Call(91, WebCall::Dialog { accept: true, text: None }));
			if !assigned {
				until(
					&mut profile,
					&events,
					|e| matches!(e, Event::Answer { call, result: Ok(WebAnswer::Done) } if call == y),
				);
			}
			send(&mut profile, eval(92, "() => window.accepted"));
			until(
				&mut profile,
				&events,
				|e| matches!(e, Event::Answer { call:92, result:Ok(WebAnswer::Value(Some(v))) } if v == "true"),
			);
		}
	}
	send(
		&mut profile,
		eval(
			3,
			"() => new Promise(resolve => { const el = document.querySelector('input'); el.focus(); \
			 el.oninput = () => resolve(el.value); })",
		),
	);
	send(
		&mut profile,
		Command::Call(10, WebCall::Input(vec![crate::WebInput::Text("typed".into())])),
	);
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 3, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""typed""#),
	);

	send(&mut profile, Command::Size(640, 360, 2.0));
	send(
		&mut profile,
		Command::Call(11, WebCall::Capture {
			rect:   None,
			full:   false,
			scale:  1.0,
			format: crate::ImageEncoding::Png,
		}),
	);
	until(&mut profile, &events, |e| {
		matches!(e, Event::Answer {
			call:   11,
			result: Ok(WebAnswer::Image { width: 640, height: 360, .. }),
		})
	});
	send(&mut profile, Command::Call(12, WebCall::Pdf));
	until(
		&mut profile,
		&events,
		|e| matches!(e,Event::Answer{call:12,result:Ok(WebAnswer::Pdf(bytes))} if bytes.starts_with(b"%PDF-")),
	);

	let disconnect = |profile: &mut Profile<'_>| {
		let target = &profile.tabs[&1].target.as_ref().unwrap().id;
		profile
			.client
			.as_mut()
			.unwrap()
			.post(None, "Target.closeTarget", json!({"targetId":target}))
			.unwrap();
		until(profile, &events, |e| matches!(e, Event::Gone(_)));
	};
	disconnect(&mut profile);
	send(&mut profile, Command::Navigate(WebNav::Reload));
	until(&mut profile, &events, loaded);
	send(&mut profile, Command::Mute(false));
	let (tx, sibling) = flume::unbounded();
	let other = Output { id: 2, events: Some(tx), ..Output::default() };
	profile
		.command((2, Command::Open { output: other, inspect: None, policy: None }))
		.unwrap();
	undriven_upload(&mut profile, &sibling, dir.path());
	// A rejected initial getFrameTree must not poison later calls.
	let session = std::mem::replace(
		&mut profile
			.tabs
			.get_mut(&2)
			.unwrap()
			.target
			.as_mut()
			.unwrap()
			.session,
		String::from("expired"),
	);
	profile.command((2, eval(16, "() => 1"))).unwrap();
	until(&mut profile, &sibling, |e| matches!(e, Event::Answer { call: 16, result: Err(_) }));
	profile
		.tabs
		.get_mut(&2)
		.unwrap()
		.target
		.as_mut()
		.unwrap()
		.session = session;
	// A recreated view receives the calls queued by Opened before its
	// initial load. The first document must see both overrides.
	profile
		.command((2, Command::Call(17, WebCall::Agent(Some("Reopened".into())))))
		.unwrap();
	profile
		.command((
			2,
			Command::Call(
				18,
				WebCall::Scripts(vec![WebScript {
					source:     "window.initial = [navigator.userAgent, document.readyState];".into(),
					world:      WebWorld::Page,
					all_frames: false,
					at_end:     false,
				}]),
			),
		))
		.unwrap();
	profile
		.command((2, Command::Load(url.to_string())))
		.unwrap();
	until(&mut profile, &sibling, loaded);
	profile
		.command((2, eval(13, "() => window.initial")))
		.unwrap();
	until(
		&mut profile,
		&sibling,
		|e| matches!(e, Event::Answer { call: 13, result: Ok(WebAnswer::Value(Some(text))) } if text == r#"["Reopened","loading"]"#),
	);
	cross_site_frame(&mut profile, &sibling);
	send(&mut profile, eval(4, "() => confirm('continue?') && window.installed"));
	until(&mut profile, &events, |e| matches!(e, Event::Page(WebPageEvent::Dialog { .. })));
	// A paused renderer cannot answer a caret query. Its sibling must
	// stay responsive before we dismiss the blocking dialog.
	send(&mut profile, Command::Caret("return document.title;"));
	profile
		.command((2, eval(14, "() => document.querySelector('a').textContent")))
		.unwrap();
	until(
		&mut profile,
		&sibling,
		|e| matches!(e,Event::Answer{call:14,result:Ok(WebAnswer::Value(Some(text)))} if text==r#""missing""#),
	);
	profile.command((2, Command::Close)).unwrap();
	send(&mut profile, Command::Call(5, WebCall::Dialog { accept: true, text: None }));
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 4, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""before load""#),
	);

	disconnect(&mut profile);
	send(&mut profile, Command::Call(6, WebCall::Scripts(Vec::new())));
	send(&mut profile, Command::Call(7, WebCall::Dialogs(false)));
	send(&mut profile, Command::Navigate(WebNav::Reload));
	until(&mut profile, &events, loaded);
	send(&mut profile, eval(8, "() => !window.installed && !confirm('continue?')"));
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 8, result: Ok(WebAnswer::Value(Some(text))) } if text == "true"),
	);

	// Wait for the trusted key press to land before navigating: Chrome
	// suppresses beforeunload prompts without transient user activation.
	send(&mut profile, Command::Focus(true));
	send(
		&mut profile,
		Command::Call(
			15,
			WebCall::Input(vec![crate::WebInput::Key {
				down: true,
				key:  "a".into(),
				code: Some("KeyA".into()),
				text: None,
				mods: Default::default(),
			}]),
		),
	);
	until(&mut profile, &events, |e| {
		matches!(e, Event::Answer { call: 15, result: Ok(WebAnswer::Done) })
	});
	send(
		&mut profile,
		eval(
			9,
			"() => { window.onbeforeunload = () => 'leave?'; document.querySelector('a').click(); }",
		),
	);
	let prompted = until(&mut profile, &events, |e| matches!(e, Event::Failed(_)));
	assert!(prompted, "the navigation must have gone through a beforeunload prompt");
	assert_eq!(profile.tabs[&1].url, url.join("missing.html").unwrap().as_str());
	until(&mut profile, &events, |e| matches!(e, Event::History { back: true, forward: false }));
}
