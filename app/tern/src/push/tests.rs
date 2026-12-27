//! The registration machine against a stand-in gateway, hosts and store.

use std::{
	cell::{Cell, RefCell},
	collections::BTreeMap,
	rc::Rc,
};

use serde_json::{Value, json};

use super::*;

/// The gateway the phone is set to.
const ORIGIN: &str = "https://gw.test";

/// A device as the stand-in gateway keeps it.
struct Registered {
	/// Its secret.
	secret: String,
	/// Its push token.
	token:  String,
	/// The origin it was registered through.
	origin: String,
	/// The token that starts its live activities by push.
	start:  Option<String>,
}

/// A gateway keeping devices and grants as `apps/push` does, answering
/// with its statuses.
#[derive(Default)]
struct Gateway {
	/// Every request heard: its method and path.
	heard:      Vec<(Method, String)>,
	/// The registration bodies heard.
	registered: Vec<Value>,
	/// The devices by id.
	devices:    BTreeMap<String, Registered>,
	/// The grants' devices by grant id.
	grants:     BTreeMap<String, String>,
	/// The running live activities' update tokens by grant id.
	tokens:     BTreeMap<String, String>,
	/// The answers queued for the hosts: the grant and the sealed text.
	answers:    Vec<(String, String)>,
	/// Ids handed out so far.
	made:       u32,
	/// Nothing answers: the network is down.
	down:       bool,
}

impl Gateway {
	/// The next id number.
	const fn next(&mut self) -> u32 {
		self.made += 1;
		self.made
	}

	/// Forgets everything, as when the push service reported the token dead.
	fn purge(&mut self) {
		self.devices.clear();
		self.grants.clear();
		self.tokens.clear();
	}

	/// A call on a registered device, already authenticated.
	fn on_device(
		&mut self,
		method: Method,
		device: &str,
		rest: &[&str],
		body: &Value,
	) -> (u16, Value) {
		match (method, rest) {
			(Method::Put, []) => {
				let token = body["alert_token"].as_str().expect("a token");
				if let Some(known) = self.devices.get_mut(device) {
					token.clone_into(&mut known.token);
				}
				(204, Value::Null)
			},
			(Method::Delete, []) => {
				self.devices.remove(device);
				self.grants.retain(|_, of| of.as_str() != device);
				(204, Value::Null)
			},
			(Method::Post, ["grants"]) => {
				let n = self.next();
				self.grants.insert(format!("g{n}"), device.to_owned());
				(201, json!({ "grant": format!("g{n}"), "secret": format!("gs{n}") }))
			},
			(Method::Delete, ["grants", grant]) => match self.grants.remove(*grant) {
				Some(_) => {
					self.tokens.remove(*grant);
					(204, Value::Null)
				},
				None => (404, json!({ "error": "not_found" })),
			},
			(Method::Put, ["activity"]) => {
				let start = body["start_token"].as_str().map(str::to_owned);
				if let Some(known) = self.devices.get_mut(device) {
					known.start = start;
				}
				(204, Value::Null)
			},
			(Method::Put, ["grants", grant, "activity"]) if self.grants.contains_key(*grant) => {
				match body["token"].as_str() {
					Some(token) => self.tokens.insert((*grant).to_owned(), token.to_owned()),
					None => self.tokens.remove(*grant),
				};
				(204, Value::Null)
			},
			(Method::Post, ["grants", grant, "answers"]) if self.grants.contains_key(*grant) => {
				let sealed = body["sealed"].as_str().expect("a sealed answer");
				self.answers.push(((*grant).to_owned(), sealed.to_owned()));
				(202, json!({}))
			},
			(Method::Put | Method::Post, ["grants", _, "activity" | "answers"]) => {
				(404, json!({ "error": "not_found" }))
			},
			_ => (400, json!({ "error": "bad_request" })),
		}
	}
}

impl Transport for Gateway {
	fn send(&mut self, request: &Request) -> Result<Reply, String> {
		if self.down {
			return Err(String::from("no route to host"));
		}
		let at = request.url.find("/v1/").expect("a v1 path");
		let (origin, path) = request.url.split_at(at);
		self.heard.push((request.method, path.to_owned()));
		let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
		let body = request.body.clone().unwrap_or_default();
		let (status, answer) = match (request.method, parts.as_slice()) {
			(Method::Post, ["v1", "devices"]) => {
				assert_eq!(request.bearer, None, "registering has no secret yet");
				let n = self.next();
				self.devices.insert(format!("d{n}"), Registered {
					secret: format!("ds{n}"),
					token:  body["alert_token"].as_str().expect("a token").to_owned(),
					origin: origin.to_owned(),
					start:  None,
				});
				self.registered.push(body);
				(201, json!({ "device": format!("d{n}"), "secret": format!("ds{n}") }))
			},
			(method, ["v1", "devices", device, rest @ ..]) => {
				let secret = self.devices.get(*device).map(|d| d.secret.clone());
				match secret {
					None => (404, json!({ "error": "not_found" })),
					Some(secret) if request.bearer.as_deref() != Some(secret.as_str()) => {
						(401, json!({ "error": "unauthorized" }))
					},
					Some(_) => self.on_device(method, device, rest, &body),
				}
			},
			_ => (400, json!({ "error": "bad_request" })),
		};
		let body = if answer.is_null() {
			Vec::new()
		} else {
			answer.to_string().into_bytes()
		};
		Ok(Reply { status, body })
	}
}

/// What a host heard over its connection.
#[derive(Default)]
struct Heard {
	/// The grants handed to it, in order.
	grants:  Vec<PushGrant>,
	/// The grants it was told to stop pushing with.
	revoked: Vec<String>,
}

/// A host's connection.
#[derive(Clone, Default)]
struct Host {
	/// Its daemon predates push.
	old:    bool,
	/// Its daemon predates live activities.
	plain:  bool,
	/// Its daemon predates failed turns alone.
	both:   bool,
	/// It answers no grant.
	silent: Rc<Cell<bool>>,
	/// What it heard.
	heard:  Rc<RefCell<Heard>>,
}

impl Host {
	/// The grants handed to it so far.
	fn grants(&self) -> Vec<PushGrant> {
		self.heard.borrow().grants.clone()
	}

	/// The grants it was told to stop pushing with.
	fn revoked(&self) -> Vec<String> {
		self.heard.borrow().revoked.clone()
	}
}

impl Link for Host {
	fn pushes(&self) -> bool {
		!self.old
	}

	fn activities(&self) -> bool {
		!self.old && !self.plain
	}

	fn turn_alerts(&self) -> bool {
		self.activities() && !self.both
	}

	fn grant(&self, grant: PushGrant) -> Result<(), String> {
		if self.silent.get() {
			return Err(String::from("no answer"));
		}
		self.heard.borrow_mut().grants.push(grant);
		Ok(())
	}

	fn revoke(&self, grant: &str) {
		self.heard.borrow_mut().revoked.push(grant.to_owned());
	}
}

/// A secret store in memory that can be locked.
#[derive(Clone, Default)]
struct Memory {
	/// What is stored.
	bytes:  Rc<RefCell<Option<Vec<u8>>>>,
	/// Reads and writes fail.
	locked: Rc<Cell<bool>>,
}

impl Store for Memory {
	fn read(&self) -> Result<Option<Vec<u8>>, String> {
		if self.locked.get() {
			return Err(String::from("locked"));
		}
		Ok(self.bytes.borrow().clone())
	}

	fn write(&self, bytes: &[u8]) -> Result<(), String> {
		if self.locked.get() {
			return Err(String::from("locked"));
		}
		*self.bytes.borrow_mut() = Some(bytes.to_vec());
		Ok(())
	}
}

/// The host at `address`, attached over connection `link` if any.
fn at(address: &str, link: Option<(u64, &Host)>) -> HostWant<Host> {
	HostWant {
		address: address.to_owned(),
		label:   address.rsplit('@').next().unwrap_or(address).to_owned(),
		link:    link.map(|(conn, host)| (conn, host.clone())),
		nudge:   0,
	}
}

/// Needs attention on, the system's token `token` (production APNs) and
/// `hosts`; no live activities.
fn want(token: Option<&str>, hosts: Vec<HostWant<Host>>) -> Want<Host> {
	Want {
		gateway: Ok(String::from(ORIGIN)),
		bundle: String::from("so.stencil.tern"),
		token: token.map(|token| PushToken {
			service: PushService::Apns { sandbox: false },
			token:   token.to_owned(),
		}),
		needs: true,
		turns: TurnAlerts::Off,
		device: String::from("phone"),
		hosts,
		activity: false,
		start_token: None,
		tokens: Vec::new(),
	}
}

/// `want` with live activities asked for, the system's token that starts
/// one (`start`) and the running activities' tokens by grant (`tokens`).
fn live(want: &Want<Host>, start: Option<&str>, tokens: &[(&str, Option<&str>)]) -> Want<Host> {
	Want {
		activity: true,
		start_token: Some(start.map(str::to_owned)),
		tokens: tokens
			.iter()
			.map(|(grant, token)| ((*grant).to_owned(), token.map(str::to_owned)))
			.collect(),
		..want.clone()
	}
}

/// A machine that registered token `aa` and handed `devbox` its grant `g2`
/// over connection 1.
fn settled(gateway: &mut Gateway, store: &Memory, devbox: &Host) -> Machine<Memory> {
	let mut machine = Machine::new(store.clone());
	let step = machine.run(&want(Some("aa"), vec![at("me@devbox", Some((1, devbox)))]), gateway);
	assert_eq!(step.retry, None);
	assert_eq!(devbox.grants().len(), 1);
	machine
}

/// The paths heard since request `from`.
fn since(gateway: &Gateway, from: usize) -> Vec<(Method, &str)> {
	gateway.heard[from..]
		.iter()
		.map(|(method, path)| (*method, path.as_str()))
		.collect()
}

#[test]
fn a_token_registers_the_device_and_every_connection_is_handed_its_hosts_grant() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = Machine::new(store.clone());
	let step = machine.run(&want(None, vec![at("me@devbox", Some((1, &devbox)))]), &mut gateway);
	assert!(gateway.heard.is_empty(), "nothing to register with before the system's token");
	assert_eq!(step, Step { keys: Some(Vec::new()), ..Step::default() });

	let wanted = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	let step = machine.run(&wanted, &mut gateway);
	let acknowledged = Pushing {
		address:  String::from("me@devbox"),
		conn:     1,
		needs:    true,
		turns:    TurnAlerts::Off,
		activity: false,
	};
	assert_eq!(step.pushing, Some(vec![acknowledged]), "the host took its grant");
	assert_eq!(since(&gateway, 0), [
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d1/grants"),
	]);
	assert_eq!(gateway.registered, [json!({
		"platform": "ios",
		"env": "production",
		"bundle": "so.stencil.tern",
		"alert_token": "aa",
	})]);
	let keys = step.keys.expect("the new grant's key");
	assert_eq!(keys.len(), 1);
	assert_eq!((keys[0].address.as_str(), keys[0].key.grant.as_str()), ("me@devbox", "g2"));
	assert_eq!(keys[0].key.host, "devbox", "the host's label is the notification's subtitle");
	let first = devbox.grants().pop().expect("handed over");
	assert_eq!(first, PushGrant {
		gateway:  String::from(ORIGIN),
		grant:    String::from("g2"),
		secret:   String::from("gs2"),
		key:      keys[0].key.key,
		device:   String::from("phone"),
		needs:    true,
		turns:    TurnAlerts::Off,
		activity: false,
	});
	assert_ne!(first.key, [0; 32], "a random key");

	assert_eq!(machine.run(&wanted, &mut gateway), Step::default(), "nothing is due");
	assert_eq!(devbox.grants().len(), 1, "once per connection");

	let again = want(Some("aa"), vec![at("me@devbox", Some((2, &devbox)))]);
	let step = machine.run(&again, &mut gateway);
	assert_eq!((step.keys, step.retry), (None, None));
	assert_eq!(step.pushing.map(|p| p[0].conn), Some(2), "acknowledged on the new connection");
	assert_eq!(devbox.grants(), [first.clone(), first.clone()], "a reconnect gets the same grant");

	// A relaunch: what was stored is handed over, nothing is registered.
	let mut relaunched = Machine::new(store);
	let step = relaunched.run(&wanted, &mut gateway);
	assert_eq!(step.keys, Some(keys));
	assert_eq!(devbox.grants().len(), 3);
	assert_eq!(gateway.heard.len(), 2, "registered and minted once");

	let both = Want { turns: TurnAlerts::All, ..wanted };
	relaunched.run(&both, &mut gateway);
	let last = devbox.grants().pop().expect("handed over");
	assert_eq!(last, PushGrant { turns: TurnAlerts::All, ..first }, "the host follows the settings");
	assert_eq!(gateway.heard.len(), 2);
}

#[test]
fn failures_alone_are_asked_only_of_a_host_that_tells_them_apart() {
	let (mut gateway, store) = (Gateway::default(), Memory::default());
	let (new, old) = (Host::default(), Host { both: true, ..Host::default() });
	let hosts = vec![at("me@new", Some((1, &new))), at("me@old", Some((1, &old)))];
	let mut machine = Machine::new(store);
	let failures = Want { turns: TurnAlerts::Failures, ..want(Some("aa"), hosts) };
	let step = machine.run(&failures, &mut gateway);
	let asked = |host: &Host| host.grants().pop().map(|g| g.turns);
	assert_eq!(asked(&new), Some(TurnAlerts::Failures));
	assert_eq!(asked(&old), Some(TurnAlerts::Off), "it would push finished turns too");
	let pushing: Vec<_> = step
		.pushing
		.expect("acknowledged")
		.iter()
		.map(|p| p.turns)
		.collect();
	assert_eq!(pushing, [TurnAlerts::Failures, TurnAlerts::Off], "the window posts the rest");
	machine.run(&Want { turns: TurnAlerts::All, ..failures }, &mut gateway);
	assert_eq!((asked(&new), asked(&old)), (Some(TurnAlerts::All), Some(TurnAlerts::All)));
}

#[test]
fn a_new_token_is_put_to_the_device_the_gateway_knows() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let rotated = want(Some("bb"), vec![at("me@devbox", Some((1, &devbox)))]);
	assert_eq!(machine.run(&rotated, &mut gateway), Step::default());
	assert_eq!(since(&gateway, 2), [(Method::Put, "/v1/devices/d1")]);
	assert_eq!(gateway.devices["d1"].token, "bb");
	assert_eq!(devbox.grants().len(), 1, "the grant stays as it is");
	machine.run(&rotated, &mut gateway);
	assert_eq!(gateway.heard.len(), 3, "told once");
}

#[test]
fn a_device_the_gateway_forgot_registers_again_and_every_host_gets_a_new_grant() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let old = devbox.grants().pop().expect("handed over");
	gateway.purge();

	// Found out telling it a new token.
	let rotated = want(Some("bb"), vec![at("me@devbox", Some((1, &devbox)))]);
	let step = machine.run(&rotated, &mut gateway);
	assert_eq!(step.retry, None);
	assert_eq!(since(&gateway, 2), [
		(Method::Put, "/v1/devices/d1"),
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d3/grants"),
	]);
	assert_eq!(gateway.devices["d3"].token, "bb");
	assert_eq!(devbox.revoked(), ["g2"], "the dead grant ends at the host");
	let new = devbox.grants().pop().expect("handed over");
	assert_eq!((new.grant.as_str(), new.secret.as_str()), ("g4", "gs4"));
	assert_ne!(new.key, old.key, "a new grant has a new key");
	let keys = step.keys.expect("the keys changed");
	assert_eq!(keys.len(), 1);
	assert_eq!((keys[0].key.grant.as_str(), keys[0].key.key), ("g4", new.key));

	// Found out minting for another host.
	gateway.purge();
	let mini = Host::default();
	let two =
		want(Some("bb"), vec![at("me@devbox", Some((1, &devbox))), at("me@mini", Some((1, &mini)))]);
	let step = machine.run(&two, &mut gateway);
	assert_eq!(step.retry, None);
	assert_eq!(since(&gateway, 5), [
		(Method::Post, "/v1/devices/d3/grants"),
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d5/grants"),
		(Method::Post, "/v1/devices/d5/grants"),
	]);
	assert_eq!(devbox.revoked(), ["g2", "g4"]);
	assert_eq!(devbox.grants().pop().map(|g| g.grant), Some(String::from("g6")));
	assert_eq!(mini.grants().pop().map(|g| g.grant), Some(String::from("g7")));
}

#[test]
fn both_settings_off_or_a_forgotten_host_ends_the_grant_at_the_host_and_the_gateway() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mini = Host::default();
	let mut machine = Machine::new(store);
	let two =
		want(Some("aa"), vec![at("me@devbox", Some((1, &devbox))), at("me@mini", Some((1, &mini)))]);
	machine.run(&two, &mut gateway);
	assert_eq!(gateway.grants.len(), 2);

	// The user forgot mini: it is out of the window, so only the gateway hears.
	let one = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	let step = machine.run(&one, &mut gateway);
	assert_eq!(since(&gateway, 3), [(Method::Delete, "/v1/devices/d1/grants/g3")]);
	let keys = step.keys.expect("one key less");
	assert_eq!(keys.len(), 1);
	assert_eq!(keys[0].address, "me@devbox");
	assert!(devbox.revoked().is_empty());

	let off = Want { needs: false, turns: TurnAlerts::Off, ..one.clone() };
	let step = machine.run(&off, &mut gateway);
	assert_eq!(devbox.revoked(), ["g2"]);
	assert_eq!(since(&gateway, 4), [(Method::Delete, "/v1/devices/d1/grants/g2")]);
	assert_eq!(
		step,
		Step { keys: Some(Vec::new()), pushing: Some(Vec::new()), retry: None },
		"no key is left and no host pushes"
	);
	assert!(gateway.grants.is_empty());
	assert!(gateway.devices.contains_key("d1"), "the device stays registered");

	// Back on: a new grant, on the connection that already had the old one.
	let step = machine.run(&one, &mut gateway);
	assert_eq!(since(&gateway, 5), [(Method::Post, "/v1/devices/d1/grants")]);
	assert_eq!(devbox.grants().pop().map(|g| g.grant), Some(String::from("g4")));
	assert_eq!(step.keys.map(|keys| keys.len()), Some(1));
}

#[test]
fn a_host_below_the_push_level_gets_no_grant() {
	let (mut gateway, store) = (Gateway::default(), Memory::default());
	let old = Host { old: true, ..Host::default() };
	let mut machine = Machine::new(store);
	let step = machine.run(&want(Some("aa"), vec![at("me@old", Some((1, &old)))]), &mut gateway);
	assert_eq!(
		step,
		Step { keys: Some(Vec::new()), ..Step::default() },
		"skipped, not retried, and it pushes nothing"
	);
	assert_eq!(since(&gateway, 0), [(Method::Post, "/v1/devices")], "no grant is minted for it");
	assert!(old.grants().is_empty());
	assert!(old.revoked().is_empty());
}

#[test]
fn a_failing_gateway_is_retried_with_growing_waits_and_nothing_due_is_lost() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = Machine::new(store.clone());
	let wanted = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	gateway.down = true;
	let waits: Vec<u64> = (0..11)
		.map(|_| {
			machine
				.run(&wanted, &mut gateway)
				.retry
				.expect("a retry")
				.as_secs()
		})
		.collect();
	assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
	assert!(devbox.grants().is_empty());

	gateway.down = false;
	assert_eq!(machine.run(&wanted, &mut gateway).retry, None);
	assert_eq!(devbox.grants().len(), 1, "registered, minted and handed over once it answers");

	// The settings go off while it is down: the host hears at once, the
	// gateway once it is back, even after a relaunch.
	gateway.down = true;
	let off = Want { needs: false, ..wanted.clone() };
	let step = machine.run(&off, &mut gateway);
	assert_eq!(step.retry.map(|wait| wait.as_secs()), Some(1), "a success starts the waits over");
	assert_eq!(step.keys, Some(Vec::new()), "the key is gone at once");
	assert_eq!(devbox.revoked(), ["g2"]);
	assert_eq!(gateway.grants.len(), 1);
	gateway.down = false;
	let mut relaunched = Machine::new(store);
	assert_eq!(relaunched.run(&off, &mut gateway).retry, None);
	assert_eq!(since(&gateway, 2), [(Method::Delete, "/v1/devices/d1/grants/g2")]);
	assert!(gateway.grants.is_empty());
}

#[test]
fn a_host_that_does_not_answer_is_handed_its_grant_at_the_next_try() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = Machine::new(store);
	let wanted = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	devbox.silent.set(true);
	let step = machine.run(&wanted, &mut gateway);
	assert_eq!(step.retry.map(|wait| wait.as_secs()), Some(1));
	assert_eq!(step.pushing, None, "a host that did not acknowledge pushes nothing for certain");
	assert_eq!(step.keys.map(|keys| keys.len()), Some(1), "the grant is kept meanwhile");
	devbox.silent.set(false);
	let step = machine.run(&wanted, &mut gateway);
	assert_eq!((step.keys, step.retry), (None, None));
	assert_eq!(step.pushing.map(|p| p.len()), Some(1), "acknowledged now");
	assert_eq!(devbox.grants().len(), 1);
	assert_eq!(gateway.heard.len(), 2, "nothing is minted twice");
}

#[test]
fn a_locked_store_registers_nothing_and_reports_no_keys() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	settled(&mut gateway, &store, &devbox);
	store.locked.set(true);
	let mut relaunched = Machine::new(store.clone());
	let wanted = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	let step = relaunched.run(&wanted, &mut gateway);
	assert_eq!(step.keys, None, "unknown is not none: the system layer keeps its keys");
	assert!(step.retry.is_some());
	assert_eq!(gateway.heard.len(), 2, "no second device while the first cannot be read");
	store.locked.set(false);
	let step = relaunched.run(&wanted, &mut gateway);
	assert_eq!(step.keys.map(|keys| keys.len()), Some(1));
	assert_eq!(gateway.heard.len(), 2);
}

#[test]
fn another_gateway_or_push_service_moves_the_registration() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let hosts = vec![at("me@devbox", Some((1, &devbox)))];

	// A gateway setting that cannot be used changes nothing.
	let unusable =
		Want { gateway: Err(String::from("not a URL")), ..want(Some("aa"), hosts.clone()) };
	assert_eq!(machine.run(&unusable, &mut gateway), Step::default());
	assert_eq!(gateway.heard.len(), 2);
	assert!(devbox.revoked().is_empty());

	let moved = Want { gateway: Ok(String::from("https://other.test")), ..want(Some("aa"), hosts) };
	let step = machine.run(&moved, &mut gateway);
	assert_eq!(step.retry, None);
	assert_eq!(since(&gateway, 2), [
		(Method::Delete, "/v1/devices/d1"),
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d3/grants"),
	]);
	assert_eq!(gateway.devices["d3"].origin, "https://other.test");
	assert_eq!(devbox.revoked(), ["g2"]);
	let handed = devbox.grants().pop().expect("handed over");
	assert_eq!((handed.gateway.as_str(), handed.grant.as_str()), ("https://other.test", "g4"));

	// The same phone under a development build: APNs' other environment.
	let mut sandbox = moved.clone();
	sandbox.token =
		Some(PushToken { service: PushService::Apns { sandbox: true }, token: String::from("cc") });
	machine.run(&sandbox, &mut gateway);
	assert_eq!(since(&gateway, 5), [
		(Method::Delete, "/v1/devices/d3"),
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d5/grants"),
	]);
	assert_eq!(gateway.registered.last().map(|body| body["env"].clone()), Some(json!("sandbox")));
}

#[test]
fn live_activity_tokens_follow_the_system_and_go_with_the_setting() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let plain = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	assert_eq!(devbox.grants().pop().map(|g| g.activity), Some(false), "not asked for");

	// The setting on, before the system said a token: the host is asked,
	// the gateway hears nothing.
	let asked = Want { activity: true, ..plain.clone() };
	let step = machine.run(&asked, &mut gateway);
	assert_eq!(step.pushing.map(|p| p[0].activity), Some(true), "handed again, acknowledged");
	assert_eq!(devbox.grants().pop().map(|g| g.activity), Some(true));
	assert_eq!(gateway.heard.len(), 2);

	let told = live(&plain, Some("80af"), &[("g2", Some("80b0"))]);
	assert_eq!(machine.run(&told, &mut gateway), Step::default());
	assert_eq!(since(&gateway, 2), [
		(Method::Put, "/v1/devices/d1/activity"),
		(Method::Put, "/v1/devices/d1/grants/g2/activity"),
	]);
	assert_eq!(gateway.devices["d1"].start.as_deref(), Some("80af"));
	assert_eq!(gateway.tokens["g2"], "80b0");
	assert_eq!(devbox.grants().len(), 3, "handed again: the host posts where it stands at once");
	machine.run(&told, &mut gateway);
	assert_eq!(gateway.heard.len(), 4, "told once");
	assert_eq!(devbox.grants().len(), 3);

	// A relaunch, before the system said its tokens again: what the
	// gateway has stays.
	let mut relaunched = Machine::new(store);
	relaunched.run(&asked, &mut gateway);
	assert_eq!(gateway.heard.len(), 4);
	assert_eq!(gateway.tokens["g2"], "80b0");

	// The activity ended and the system rotated the token that starts one.
	let ended = live(&plain, Some("80b1"), &[("g2", None)]);
	relaunched.run(&ended, &mut gateway);
	assert_eq!(since(&gateway, 4), [
		(Method::Put, "/v1/devices/d1/activity"),
		(Method::Put, "/v1/devices/d1/grants/g2/activity"),
	]);
	assert_eq!(gateway.devices["d1"].start.as_deref(), Some("80b1"));
	assert!(gateway.tokens.is_empty(), "cleared with null");
	// A token of a grant this phone does not hold is nobody's.
	let stray = live(&plain, Some("80b1"), &[("g2", None), ("g9", Some("80b2"))]);
	relaunched.run(&stray, &mut gateway);
	assert_eq!(gateway.heard.len(), 6);

	// Live Activity off while one runs: both tokens go, and the host is
	// told to post none.
	let running = live(&plain, Some("80b1"), &[("g2", Some("80b3"))]);
	relaunched.run(&running, &mut gateway);
	assert_eq!(gateway.tokens["g2"], "80b3");
	let off = Want { activity: false, ..running };
	let step = relaunched.run(&off, &mut gateway);
	assert_eq!(since(&gateway, 7), [
		(Method::Put, "/v1/devices/d1/activity"),
		(Method::Put, "/v1/devices/d1/grants/g2/activity"),
	]);
	assert_eq!(gateway.devices["d1"].start, None);
	assert!(gateway.tokens.is_empty());
	assert_eq!(step.pushing.map(|p| p[0].activity), Some(false));
	assert_eq!(devbox.grants().pop().map(|g| (g.needs, g.activity)), Some((true, false)));
}

#[test]
fn a_token_the_gateway_did_not_take_is_told_again_and_a_new_device_hears_them_all() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let plain = want(Some("aa"), vec![at("me@devbox", Some((1, &devbox)))]);
	let told = live(&plain, Some("80af"), &[("g2", Some("80b0"))]);
	gateway.down = true;
	assert_eq!(
		machine
			.run(&told, &mut gateway)
			.retry
			.map(|wait| wait.as_secs()),
		Some(1)
	);
	assert_eq!(
		machine
			.run(&told, &mut gateway)
			.retry
			.map(|wait| wait.as_secs()),
		Some(2)
	);
	gateway.down = false;
	assert_eq!(machine.run(&told, &mut gateway).retry, None);
	assert_eq!(gateway.devices["d1"].start.as_deref(), Some("80af"));
	assert_eq!(gateway.tokens["g2"], "80b0");

	// The gateway forgot the device; found out telling it a new token.
	gateway.purge();
	let rotated = live(&plain, Some("80b1"), &[("g2", Some("80b0"))]);
	let step = machine.run(&rotated, &mut gateway);
	assert_eq!(step.retry, None);
	assert_eq!(since(&gateway, 4), [
		(Method::Put, "/v1/devices/d1/activity"),
		(Method::Post, "/v1/devices"),
		(Method::Post, "/v1/devices/d3/grants"),
		(Method::Put, "/v1/devices/d3/activity"),
	]);
	assert_eq!(gateway.devices["d3"].start.as_deref(), Some("80b1"));
	assert!(gateway.tokens.is_empty(), "the old grant's activity is not the new grant's");

	// Both notification settings off: no grant is left to post with, so
	// the token that starts an activity goes too.
	let silent = Want { needs: false, ..rotated };
	machine.run(&silent, &mut gateway);
	assert_eq!(since(&gateway, 8), [
		(Method::Delete, "/v1/devices/d3/grants/g4"),
		(Method::Put, "/v1/devices/d3/activity"),
	]);
	assert_eq!(gateway.devices["d3"].start, None);
}

#[test]
fn a_host_below_the_activity_level_is_not_asked_for_one() {
	let (mut gateway, store) = (Gateway::default(), Memory::default());
	let (devbox, mini) = (Host::default(), Host { plain: true, ..Host::default() });
	let mut machine = Machine::new(store);
	let hosts = vec![at("me@devbox", Some((1, &devbox))), at("me@mini", Some((1, &mini)))];
	let step = machine.run(&live(&want(Some("aa"), hosts), None, &[]), &mut gateway);
	assert_eq!(step.retry, None);
	assert_eq!(devbox.grants().pop().map(|g| g.activity), Some(true));
	assert_eq!(mini.grants().pop().map(|g| (g.needs, g.activity)), Some((true, false)));
	let posts: Vec<(String, bool)> = step
		.pushing
		.expect("both acknowledged")
		.into_iter()
		.map(|p| (p.address, p.activity))
		.collect();
	assert_eq!(posts, [(String::from("me@devbox"), true), (String::from("me@mini"), false)]);
}

#[test]
fn a_nudged_host_is_handed_its_grant_again_so_it_posts_where_it_stands() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	let mut machine = settled(&mut gateway, &store, &devbox);
	let asked = |nudge| {
		let host = HostWant { nudge, ..at("me@devbox", Some((1, &devbox))) };
		Want { activity: true, ..want(Some("aa"), vec![host]) }
	};
	machine.run(&asked(0), &mut gateway);
	assert_eq!(devbox.grants().len(), 2, "asked for live activities");
	assert_eq!(machine.run(&asked(0), &mut gateway), Step::default());
	// The window showed the surface waiting, without the buttons.
	assert_eq!(machine.run(&asked(1), &mut gateway), Step::default(), "nothing new to report");
	let grants = devbox.grants();
	assert_eq!(grants.len(), 3);
	assert_eq!(grants[2], grants[1], "the same grant, said again");
	machine.run(&asked(1), &mut gateway);
	assert_eq!(devbox.grants().len(), 3, "once per nudge");
	assert_eq!(gateway.heard.len(), 2, "the gateway hears nothing of it");
}

/// A press of `answer` for approval `ask-7` on grant `grant`'s activity.
fn pressed(grant: &str, answer: &str) -> Pressed {
	Pressed { grant: grant.to_owned(), ask: String::from("ask-7"), answer: answer.to_owned() }
}

#[test]
fn an_answer_reaches_the_gateway_sealed_for_its_grants_host() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	settled(&mut gateway, &store, &devbox);
	let key = devbox.grants().pop().expect("handed over").key;

	// The system launched the app for the button: nothing but the store,
	// no window's want and no host attached.
	let mut launched = Machine::new(store);
	let sent = launched.answer(&pressed("g2", "allow-session"), 1_794_330_042, &mut gateway);
	assert_eq!(sent, Ok(()));
	assert_eq!(since(&gateway, 2), [(Method::Post, "/v1/devices/d1/grants/g2/answers")]);
	let (grant, sealed) = gateway.answers.pop().expect("queued");
	assert_eq!(grant, "g2");
	assert_eq!(
		activity::open_reply(&sealed, &key, "g2"),
		Some(activity::Reply {
			ask:    String::from("ask-7"),
			answer: String::from("allow-session"),
			at:     1_794_330_042,
		}),
		"the host opens it with the grant's key"
	);
	assert_eq!(activity::open_reply(&sealed, &[0; 32], "g2"), None, "nobody else does");
}

#[test]
fn an_answer_this_phone_cannot_seal_or_send_posts_nothing() {
	let (mut gateway, store, devbox) = (Gateway::default(), Memory::default(), Host::default());
	settled(&mut gateway, &store, &devbox);
	let mut machine = Machine::new(store.clone());
	assert_eq!(
		machine.answer(&pressed("g9", "deny"), 1, &mut gateway),
		Err(AnswerError::Unheld),
		"a grant this phone does not hold"
	);
	assert_eq!(
		machine.answer(&pressed("g2", "open"), 1, &mut gateway),
		Err(AnswerError::NotAnAnswer(String::from("open"))),
		"a button that answers nothing"
	);
	let mut fresh = Machine::new(Memory::default());
	assert_eq!(
		fresh.answer(&pressed("g2", "deny"), 1, &mut gateway),
		Err(AnswerError::Unheld),
		"a phone that never registered"
	);
	store.locked.set(true);
	let mut locked = Machine::new(store.clone());
	let unread = locked.answer(&pressed("g2", "deny"), 1, &mut gateway);
	assert!(matches!(unread, Err(AnswerError::Store(_))), "the grant's key cannot be read");
	assert_eq!(gateway.heard.len(), 2, "nothing was posted");
	assert!(gateway.answers.is_empty());

	// The store opens, the network is down: the error says so.
	store.locked.set(false);
	gateway.down = true;
	assert!(matches!(
		locked.answer(&pressed("g2", "deny"), 1, &mut gateway),
		Err(AnswerError::Gateway(GatewayError::Unavailable(_)))
	));
	// The gateway no longer knows the grant.
	gateway.down = false;
	gateway.purge();
	assert_eq!(
		locked.answer(&pressed("g2", "deny"), 1, &mut gateway),
		Err(AnswerError::Gateway(GatewayError::Gone))
	);
	assert!(gateway.answers.is_empty());
}

#[test]
fn a_live_surfaces_notification_id_names_its_grant() {
	assert_eq!(surface("a-b_c.activity"), Some("a-b_c"));
	for id in ["a-b_c.pane-12", "a-b_c", ".activity", "pane:12", ""] {
		assert_eq!(surface(id), None, "{id:?}");
	}
	assert_eq!(pushed("a-b_c.activity"), None, "a surface is no pane's notification");
	// No id is both: one ends in the pane's digits, the other in the mark.
	assert_eq!(pushed("a-b_c.pane-7.activity"), None);
	assert_eq!(surface("a-b_c.activity.pane-7"), None);
	assert_eq!(pushed("a-b_c.activity.pane-7"), Some(("a-b_c.activity", 7)));
}

#[test]
fn pushed_ids_name_their_host_and_pane() {
	let grants = [(String::from("a-b_c"), String::from("me@devbox"))];
	assert_eq!(pane_of("a-b_c.pane-12", &grants), Some(("me@devbox", 12)));
	assert_eq!(id("a-b_c", 12), "a-b_c.pane-12", "what removes the pushed notification");
	assert_eq!(pane_of("other.pane-12", &grants), None, "a grant this phone does not hold");
	assert_eq!(pane_of("pane:12", &grants), None, "a local notification's id");
	assert_eq!(pane_of("a-b_c.pane-12.pane-3", &grants), None, "the grant is all before the mark");
	let malformed = [
		"",
		"a-b_c",
		"a-b_c.pane-",
		"a-b_c.pane-x",
		"a-b_c.pane-+3",
		"a-b_c.pane--3",
		"a-b_c.pane-3 ",
		"a-b_c.pane- 3",
		"a-b_c.pane-3.",
		"a-b_c.pane-0x3",
		"a-b_c.pane-99999999999999999999999",
		"a-b_c.pane:3",
		".pane-3",
	];
	for id in malformed {
		assert_eq!(pushed(id), None, "{id:?}");
	}
}
