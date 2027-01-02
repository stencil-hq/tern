//! Calls on a phone: one at a time, each started within its time, and however
//! one ends, the phone's side goes after the peer closed, and no microphone is
//! still opening, and before the program hears of it. The peers' start is the
//! tests' own, so none opens a device.
//!
//! No test needs a thread to be quick. What must come is waited for as long
//! as it takes: an answer to a query, a call's end, a side let go. What it
//! says is judged once it came. What must not come is watched for by the
//! calls' own thread ([`watch`]): one that pauses gets to what is due there
//! late, and to the end of the watch later still. No pause fails a call that
//! did right. The limits a test does not wait for never pass ([`NEVER`]), and a
//! wait that never ends is the harness's to end.

use std::mem;

use super::*;
use crate::daemon::{
	client::recording,
	wire::{self, Request},
};

/// The host the calls come from.
const HOST: HostId = 1;

/// Why the phone refuses.
const DENIED: &str = "denied";

/// Why a peer failed.
const FAILED: &str = "failed";

/// The SDP offer of a peer that started.
const SDP: &str = "offer";

/// How long a test watches for what must not happen.
const WATCHED: Duration = Duration::from_millis(200);

/// A limit no test waits for: none runs that long.
const NEVER: Duration = Duration::from_hours(24);

/// Nothing was sent.
const NOTHING: [Request; 0] = [];

/// What a peer does last before it started.
type Last = Box<dyn FnOnce() + Send>;

/// How a call's side was let go: whether under an open microphone, and what
/// had been sent by then.
type Gone = (bool, Vec<Request>);

/// A window on a phone that starts a call's side, and its peer, when the test
/// says so.
pub struct Rig {
	pub live:   LiveAudio,
	client:     Client,
	sent:       Arc<Mutex<Vec<Request>>>,
	/// The news channel of each side started.
	phones:     flume::Receiver<flume::Sender<PhoneNews>>,
	/// What the next side says as it starts, on the calls' thread: no other
	/// thread, and no timer, comes in between.
	pub says:   flume::Sender<PhoneNews>,
	/// Told of each peer that begins to start.
	peers:      flume::Receiver<()>,
	/// Lets the next peer start.
	pub starts: flume::Sender<Last>,
	/// How each side was let go.
	pub gone:   flume::Receiver<Gone>,
}

/// What a call's peer has of the devices.
#[derive(Default)]
struct Devices {
	/// It is starting, and may be opening one.
	opening: bool,
	/// It has them until it closes.
	peer:    Weak<LivePeerCore>,
}

/// The phone's side of one call.
struct Side {
	devices: Arc<Mutex<Devices>>,
	sent:    Arc<Mutex<Vec<Request>>>,
	goes:    flume::Sender<Gone>,
}

/// Says how it was let go, for the test to judge ([`let_go`]): a panic here
/// would end the task that closes the call, and leave the test waiting.
impl Drop for Side {
	fn drop(&mut self) {
		let devices = self.devices.lock();
		let peer = devices.peer.upgrade();
		let open = devices.opening || peer.is_some_and(|peer| !peer.is_closing());
		let sent = self.sent.lock().clone();
		let _ = self.goes.send((open, sent));
	}
}

/// A rig whose calls have all the time to start, and run up to no limit.
pub fn rig() -> Rig {
	rig_of(NEVER, NEVER, NEVER)
}

/// A [`rig`] whose calls may take `within` to start, and go on for `unheard`
/// without their microphone and for `unanswered` without an answer.
fn rig_of(within: Duration, unheard: Duration, unanswered: Duration) -> Rig {
	let (client, sent) = recording(wire::LIVE_AUDIO_LEVEL, None);
	let (started, phones) = flume::unbounded();
	let (says, said) = flume::unbounded::<PhoneNews>();
	let (opens, peers) = flume::unbounded();
	let (starts, lasts) = flume::unbounded::<Last>();
	let (goes, gone) = flume::unbounded();
	let devices = Arc::<Mutex<Devices>>::default();
	let side = (Arc::clone(&devices), Arc::clone(&sent));
	let start = move |news: flume::Sender<PhoneNews>| -> Box<dyn Send> {
		if let Ok(first) = said.try_recv() {
			let _ = news.send(first);
		}
		let _ = started.send(news);
		let (devices, sent) = side.clone();
		Box::new(Side { devices, sent, goes: goes.clone() })
	};
	let start_peer = move |peer: Arc<LivePeerCore>| -> Starting {
		*devices.lock() = Devices { opening: true, peer: Arc::downgrade(&peer) };
		let _ = opens.send(());
		let (devices, lasts) = (Arc::clone(&devices), lasts.clone());
		Box::pin(async move {
			let started = tokio::select! {
				Ok(last) = lasts.recv_async() => {
					last();
					Ok(SDP.to_owned())
				},
				_ = peer.wait_for_open(u32::MAX) => Err("the peer closed".to_owned()),
			};
			devices.lock().opening = false;
			started
		})
	};
	let phone = Phone { start: Box::new(start), within };
	let live = LiveAudio {
		calls: Arc::default(),
		start_peer: Arc::new(start_peer),
		phone: Some(Arc::new(phone)),
		unheard,
		unanswered,
	};
	Rig { live, client, sent, phones, says, peers, starts, gone }
}

/// A [`rig_of`] a desktop, without a phone's side and with short limits, and
/// pane 1's call as its peer starts: once that did, the call may be over before
/// the test looks for it.
fn desktop() -> (Rig, Arc<Hosted>) {
	let mut rig = rig_of(NEVER, WATCHED / 2, WATCHED / 2);
	rig.live.phone = None;
	rig.ask(1, LiveAsk::Offer);
	next(&rig.peers);
	let hosted = rig.hosted().expect("the call starts");
	(rig, hosted)
}

fn media() -> Media {
	Media { input: None, output: None, processing: AudioProcessing::default() }
}

/// What the phone did next, however long that takes.
pub fn next<T>(heard: &flume::Receiver<T>) -> T {
	heard.recv().expect("the rig is gone")
}

/// What had been sent when the phone's side of a call was let go, however
/// long that takes. No microphone was open then.
pub fn let_go(gone: &flume::Receiver<Gone>) -> Vec<Request> {
	let (open, sent) = next(gone);
	assert!(!open, "the phone was let go under an open microphone");
	sent
}

/// Lets `limit` pass on the clock the calls read, whatever the sleep's own
/// makes of it.
fn pass(limit: Duration) {
	let from = Instant::now();
	while from.elapsed() < limit {
		std::thread::sleep(limit.saturating_sub(from.elapsed()));
	}
}

/// Watches for what must not come. The calls' thread does so itself: what is
/// due there by then comes first, however late that thread gets to it.
fn watch() {
	let (over, watched) = flume::unbounded();
	stencil_os::io(Qos::Interactive).spawn(async move {
		tokio::time::sleep(WATCHED).await;
		let _ = over.send(());
	});
	next(&watched);
}

/// Keeps omp-voice's microphone opener in an open that opens no device, as a
/// system slow to open one does, until what this returns is dropped.
fn opening() -> flume::Sender<()> {
	let (release, held) = flume::unbounded::<()>();
	let (entered, opener) = flume::unbounded();
	// Dropped before the job runs, the open would be cancelled.
	let _job = open_capture(PROCESSING_SAMPLE_RATE, CaptureOptions::default(), move || {
		let _ = entered.send(());
		let _ = held.recv();
		None::<(fn(&[f32]), ())>
	});
	next(&opener);
	release
}

/// Holds up the thread every call runs on, as a speaker slow to open does,
/// until what this returns is dropped.
fn hold_up() -> flume::Sender<()> {
	let (release, held) = flume::unbounded::<()>();
	let (entered, thread) = flume::unbounded();
	stencil_os::io(Qos::Interactive).spawn(async move {
		let _ = entered.send(());
		let _ = held.recv();
	});
	next(&thread);
	release
}

/// Pane 1's program was told that its call failed.
fn ended() -> Request {
	ended_with(FAILED)
}

/// Pane 1's program was told that its call ended, and `why`.
fn ended_with(why: &str) -> Request {
	Request::LiveEvent {
		pane:  1,
		call:  "c".to_owned(),
		event: LiveEvent::Ended { error: Some(why.to_owned()) },
	}
}

/// Pane 1's program got its call's offer.
fn offered() -> Request {
	Request::LiveReply {
		pane:  1,
		call:  "c".to_owned(),
		op:    LiveOp::Offer,
		sdp:   Some(SDP.to_owned()),
		error: None,
	}
}

/// Pane `pane`'s query `op` was answered: `error`, if it failed.
fn answered(pane: u64, op: LiveOp, error: Option<&str>) -> Request {
	Request::LiveReply { pane, call: "c".to_owned(), op, sdp: None, error: error.map(str::to_owned) }
}

impl Rig {
	/// Pane `pane`'s program asks `ask` of its call.
	fn ask(&self, pane: u64, ask: LiveAsk) {
		let call = (pane, "c".to_owned(), self.client.conn_id());
		self.live.call(HOST, &self.client, call, ask, &media());
	}

	/// The first `times` of what was sent that `is` picks, however long they
	/// take to come.
	fn first(&self, times: usize, is: impl Fn(&Request) -> bool) -> Vec<Request> {
		loop {
			let found: Vec<_> = self
				.sent
				.lock()
				.iter()
				.filter(|sent| is(sent))
				.take(times)
				.cloned()
				.collect();
			if found.len() == times {
				return found;
			}
			std::thread::sleep(Duration::from_millis(2));
		}
	}

	/// The answers to the first `times` queries `op` of pane `pane` answered,
	/// however long they take.
	fn replies(&self, pane: u64, op: LiveOp, times: usize) -> Vec<Request> {
		let of = (pane, op);
		let reply =
			|sent: &Request| matches!(sent, Request::LiveReply { pane, op, .. } if (*pane, *op) == of);
		self.first(times, reply)
	}

	/// The answer to the first query `op` of pane `pane` answered, however
	/// long it takes.
	fn reply(&self, pane: u64, op: LiveOp) -> Request {
		self.replies(pane, op, 1).remove(0)
	}

	/// The first thing pane 1's program is told of its call, however long that
	/// takes.
	fn event(&self) -> Request {
		self
			.first(1, |sent| matches!(sent, Request::LiveEvent { .. }))
			.remove(0)
	}

	/// What pane 1's program is told of its call's end, however long that
	/// takes.
	fn end(&self) -> Request {
		let end =
			|sent: &Request| matches!(sent, Request::LiveEvent { event: LiveEvent::Ended { .. }, .. });
		self.first(1, end).remove(0)
	}

	/// How often `answer` was sent.
	fn count(&self, answer: &Request) -> usize {
		self
			.sent
			.lock()
			.iter()
			.filter(|sent| *sent == answer)
			.count()
	}

	/// How many calls start or run, whatever their host and pane.
	pub fn open(&self) -> usize {
		self.live.calls.lock().open.len()
	}

	/// Waits until every call that ended closed, however long that takes: the
	/// phone can host another then.
	pub fn freed(&self) {
		while !self.live.calls.lock().closing.is_empty() {
			std::thread::sleep(Duration::from_millis(2));
		}
	}

	/// Pane 1's call.
	fn key(&self) -> Key {
		(HOST, self.client.conn_id(), 1, "c".to_owned())
	}

	/// Pane 1's call, while it is open.
	fn hosted(&self) -> Option<Arc<Hosted>> {
		self.live.calls.lock().open.get(&self.key()).cloned()
	}

	/// The levels of pane 1's call, while it is open.
	fn levels(&self) -> Option<Arc<Levels>> {
		Some(Arc::clone(&self.hosted()?.levels))
	}

	/// Pane 1's call goes on for `unheard` without its microphone and for
	/// `unanswered` without an answer, from now on.
	fn limit(&self, unheard: Option<Duration>, unanswered: Duration) {
		let calls = Arc::downgrade(&self.live.calls);
		let levels = self.levels().expect("the call runs");
		report_levels(&calls, &self.client, &self.key(), &levels, unheard, unanswered);
	}

	/// What the peer of pane 1's call, whose levels are `levels`, calls.
	fn callbacks(&self, levels: &Arc<Levels>) -> LiveCallbacks {
		callbacks(Arc::downgrade(&self.live.calls), self.key(), &self.client, levels)
	}

	/// The microphone of pane 1's call, whose levels are `levels`, reports now:
	/// what its program is told of that, if the call still runs. The calls'
	/// thread is held up meanwhile: it reads one level after the other, and
	/// might tell of half a report.
	fn report(&self, levels: &Arc<Levels>) -> Request {
		(self.callbacks(levels).levels)(0.5, 0.25);
		let event = LiveEvent::Levels { input: 0.5, output: 0.25 };
		Request::LiveEvent { pane: 1, call: "c".to_owned(), event }
	}

	/// The peer of pane 1's call, which may be over, fails.
	fn fail(&self) {
		(self.callbacks(&Arc::new(Levels::new())).failure)(FAILED.to_owned());
	}

	/// Pane 1's call as its peer starts, and the phone's news of it.
	fn starting(&self) -> flume::Sender<PhoneNews> {
		self.ask(1, LiveAsk::Offer);
		let news = next(&self.phones);
		news.send(Ok(())).unwrap();
		next(&self.peers);
		news
	}

	/// Pane 1's call as it runs, and the phone's news of it.
	fn running(&self) -> flume::Sender<PhoneNews> {
		self.starts.send(Box::new(|| ())).unwrap();
		let news = self.starting();
		assert_eq!(self.reply(1, LiveOp::Offer), offered());
		news
	}
}

#[test]
fn a_phone_hosts_one_call_and_says_why_it_refuses() {
	let busy = [answered(2, LiveOp::Offer, Some(BUSY))];
	let rig = rig();
	rig.ask(1, LiveAsk::Offer);
	let news = next(&rig.phones);
	rig.ask(2, LiveAsk::Offer);
	assert_eq!(*rig.sent.lock(), busy);

	news.send(Err(DENIED)).unwrap();
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(DENIED)));
	assert_eq!(let_go(&rig.gone), busy, "let go before the answer");

	rig.ask(2, LiveAsk::Offer);
	next(&rig.phones);
}

/// omp moves a call by closing it and offering another once that is
/// answered; one closed while its user still reads the permission question,
/// or while its peer starts, must not start afterwards.
#[test]
fn a_call_closed_while_it_starts_leaves_the_phone_to_the_next() {
	for ready in [false, true] {
		let rig = rig();
		let news = if ready {
			rig.starting()
		} else {
			rig.ask(1, LiveAsk::Offer);
			next(&rig.phones)
		};
		rig.ask(1, LiveAsk::Close);
		assert_eq!(rig.reply(1, LiveOp::Close), answered(1, LiveOp::Close, None));
		assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(ENDED)));
		assert_eq!(let_go(&rig.gone), NOTHING, "let go before either answer");
		let _ = news.send(Ok(()));

		rig.ask(1, LiveAsk::Offer);
		next(&rig.phones);
	}
}

/// The app swiped out of Recents, say, before the peer has its microphone.
#[test]
fn a_start_ends_with_the_phones_side() {
	let rig = rig();
	rig.starting().send(Err(DENIED)).unwrap();
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(DENIED)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before the answer");

	rig.ask(1, LiveAsk::Offer);
	next(&rig.phones);
}

/// omp gives a call up that takes longer to start, and closes nothing then.
/// Here its user neither allows the microphone in time nor refuses it.
#[test]
fn a_call_starts_no_peer_unless_its_phone_is_ready_in_time() {
	let rig = rig_of(WATCHED / 2, NEVER, NEVER);
	rig.ask(1, LiveAsk::Offer);
	let _news = next(&rig.phones);
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(NOT_READY)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before the answer");
	assert!(rig.peers.is_empty(), "a peer started without the phone's side");
}

/// The phone's side runs, but the peer does not get its devices in time: it
/// is closed, and its start is over before the phone is let go.
#[test]
fn a_peer_that_takes_too_long_to_start_is_closed() {
	let rig = rig_of(WATCHED / 2, NEVER, NEVER);
	rig.says.send(Ok(())).unwrap();
	rig.ask(1, LiveAsk::Offer);
	next(&rig.peers);
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(NOT_READY)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before the answer");
}

/// Opening the speaker blocks the calls' thread, and no timer runs on it
/// then: a peer that started all the same, but after the call's time, is
/// closed like one that did not start. The side runs and the speaker opens
/// in one turn of that thread, as both were told before the offer: no timer
/// fires in it, so only the look at the clock after the open can refuse.
#[test]
fn a_peer_that_started_too_late_is_closed() {
	let within = WATCHED / 2;
	let rig = rig_of(within, NEVER, NEVER);
	let (opens, opened) = flume::unbounded();
	rig.says.send(Ok(())).unwrap();
	let open = move || {
		pass(within);
		let _ = opens.send(());
	};
	rig.starts.send(Box::new(open)).unwrap();
	rig.ask(1, LiveAsk::Offer);
	next(&opened);
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(NOT_READY)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before the answer");
}

#[test]
fn a_call_closed_just_as_it_started_does_not_run() {
	let rig = rig();
	let (live, client) = (rig.live.clone(), rig.client.clone());
	let last = move || {
		let call = (1, "c".to_owned(), client.conn_id());
		live.call(HOST, &client, call, LiveAsk::Close, &media());
	};
	rig.starts.send(Box::new(last)).unwrap();
	let opening = opening();
	rig.starting();
	// The opener holds up whatever closes the call: an answer that does not
	// wait for that is sent by now.
	watch();
	drop(opening);
	assert_eq!(rig.reply(1, LiveOp::Close), answered(1, LiveOp::Close, None));
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(ENDED)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before either answer");
}

/// Nobody would be left to close its microphone.
#[test]
fn a_call_whose_window_went_just_as_it_started_does_not_run() {
	let mut rig = rig();
	rig.starting();
	let live = mem::take(&mut rig.live);
	rig.starts.send(Box::new(move || drop(live))).unwrap();
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(ENDED)));
	assert_eq!(let_go(&rig.gone), NOTHING, "let go before the answer");
}

#[test]
fn every_end_of_a_running_call_lets_the_phone_go() {
	let ends: [fn(&Rig, &flume::Sender<PhoneNews>); 4] = [
		|rig, _| rig.ask(1, LiveAsk::Close),
		|rig, _| rig.fail(),
		|rig, _| rig.live.reconnected(HOST, None),
		|_, news| news.send(Err(DENIED)).unwrap(),
	];
	for end in ends {
		let rig = rig();
		let news = rig.running();
		end(&rig, &news);
		assert_eq!(let_go(&rig.gone), [offered()], "let go before the program heard");
		assert!(rig.live.calls.lock().open.is_empty());
	}

	let rig = rig();
	let _news = rig.running();
	drop(rig.live);
	assert_eq!(let_go(&rig.gone), [offered()]);
}

/// The system takes its time to let go, as of a headset. The calls' thread
/// goes on meanwhile, but the program is not told yet, nor the phone free.
#[test]
fn a_phone_slow_to_let_go_holds_up_no_other_call() {
	let mut rig = rig();
	// Each side waits, as it is let go, until the test hears of it.
	let (goes, gone) = flume::bounded(0);
	let sent = Arc::clone(&rig.sent);
	let start = move |news: flume::Sender<PhoneNews>| -> Box<dyn Send> {
		news.send(Err(DENIED)).unwrap();
		Box::new(Side { devices: Arc::default(), sent: Arc::clone(&sent), goes: goes.clone() })
	};
	rig.live.phone = Some(Arc::new(Phone { start: Box::new(start), within: NEVER }));
	rig.ask(1, LiveAsk::Offer);
	watch();
	assert_eq!(*rig.sent.lock(), NOTHING, "told before the phone was let go");
	rig.ask(2, LiveAsk::Offer);
	let busy = [answered(2, LiveOp::Offer, Some(BUSY))];
	assert_eq!(*rig.sent.lock(), busy, "the phone is busy until it was let go");

	let_go(&gone);
	assert_eq!(rig.reply(1, LiveOp::Offer), answered(1, LiveOp::Offer, Some(DENIED)));
}

/// The system may still open the microphone of a peer that closed as it
/// started; the phone's side is what tells the user so.
#[test]
fn a_closing_call_keeps_the_phone_while_a_microphone_opens() {
	let closed = answered(1, LiveOp::Close, None);
	for runs in [false, true] {
		let rig = rig();
		let _news = if runs { rig.running() } else { rig.starting() };
		let mut sent = if runs { vec![offered()] } else { Vec::new() };
		let opening = opening();
		// Asked twice, say by its pane as that goes away.
		rig.ask(1, LiveAsk::Close);
		rig.ask(1, LiveAsk::Close);
		// Its end is the program's own by now.
		rig.fail();
		watch();
		assert!(rig.gone.is_empty(), "let go under an opening microphone");
		assert_eq!(*rig.sent.lock(), sent, "told before the microphone closed");
		rig.ask(2, LiveAsk::Offer);
		sent.push(answered(2, LiveOp::Offer, Some(BUSY)));
		assert_eq!(*rig.sent.lock(), sent, "the phone is busy until the microphone closed");

		drop(opening);
		assert_eq!(let_go(&rig.gone), sent, "let go before either answer");
		assert_eq!(rig.replies(1, LiveOp::Close, 2), [closed.clone(), closed.clone()]);
		watch();
		assert_eq!(rig.count(&ended()), 0);
		rig.ask(2, LiveAsk::Offer);
		next(&rig.phones);
	}
}

/// The daemon answers a waiting `live-close` with the call's end, and omp
/// then takes the phone as free.
#[test]
fn a_failed_call_ends_for_its_program_once_it_closed() {
	let rig = rig();
	let _news = rig.running();
	let opening = opening();
	rig.fail();
	rig.ask(1, LiveAsk::Close);
	watch();
	assert!(rig.gone.is_empty(), "let go under an opening microphone");
	assert_eq!(*rig.sent.lock(), [offered()], "told before the microphone closed");

	drop(opening);
	assert_eq!(let_go(&rig.gone), [offered()], "let go before the program heard");
	assert_eq!(rig.end(), ended());
	assert_eq!(rig.reply(1, LiveOp::Close), answered(1, LiveOp::Close, None));
	rig.fail();
	watch();
	assert_eq!(rig.count(&ended()), 1);
}

/// `rig`'s call runs up to a limit that passes while this waits. The calls'
/// own thread ends it there: its program hears `why` once, and only after the
/// phone was let go, which is then the next call's.
fn ends_at_its_limit(rig: &Rig, why: &str) {
	let told = ended_with(why);
	let _news = rig.running();
	assert_eq!(let_go(&rig.gone), [offered()], "let go before the program heard");
	assert_eq!(rig.end(), told);

	// The phone is the next call's, which gets no further than its start.
	rig.ask(1, LiveAsk::Offer);
	let _next = next(&rig.phones);
	watch();
	assert_eq!(rig.count(&told), 1);
}

/// omp-voice does not say when it gives up a microphone it lost, or one that
/// never delivered.
#[test]
fn a_call_on_a_phone_ends_without_its_microphone() {
	ends_at_its_limit(&rig_of(NEVER, WATCHED / 2, NEVER), NO_MICROPHONE);
}

/// omp neither answers nor closes a call whose offer came after it gave up.
#[test]
fn a_call_on_a_phone_ends_without_an_answer() {
	ends_at_its_limit(&rig_of(NEVER, NEVER, WATCHED / 2), NOT_ANSWERED);
}

/// The calls' thread can be held up for long, as by a speaker slow to open,
/// and none of its ticks runs then. The time passed all the same, and the
/// microphone's last report is as old as it is, not as new as the tick that
/// sees it. The call has its limits only once the thread is held up: none can
/// pass before.
#[test]
fn a_limit_holds_while_no_call_can_run() {
	let limit = Duration::from_secs(1);
	let limits = [(limit, NEVER, NO_MICROPHONE), (NEVER, limit, NOT_ANSWERED)];
	for (unheard, unanswered, why) in limits {
		let rig = rig();
		let _news = rig.running();
		let levels = rig.levels().expect("the call runs");
		// The levels that run since the offer, without a limit to reach, tell of
		// this one, and then of no other like it.
		let held_up = hold_up();
		let told = rig.report(&levels);
		drop(held_up);
		assert_eq!(rig.event(), told);
		let held_up = hold_up();
		rig.limit(Some(unheard), unanswered);
		rig.report(&levels);
		pass(limit);
		drop(held_up);
		// It ends before the levels that have its limits tell of the report.
		let events = rig.first(2, |sent| matches!(sent, Request::LiveEvent { .. }));
		assert_eq!(events, [told, ended_with(why)], "the call went on past its limit");
	}
}

/// omp-voice's microphone reports on a thread of its own, also while the
/// calls' is held up: a report counts from when it came.
#[test]
fn a_report_keeps_a_call_from_when_it_came() {
	let [never, early, late, steady] = [(); 4].map(|()| Levels::new());
	let offered = Instant::now();
	let at = |seconds| offered + Duration::from_secs(seconds);
	let unheard = Some(Duration::from_secs(20));
	let over = |levels: &Levels, seconds| levels.over(offered, at(seconds), unheard, Duration::MAX);
	// Without any, the offer's time counts.
	assert_eq!(over(&never, 19), None);
	assert_eq!(over(&never, 20), Some(NO_MICROPHONE));

	// One just before the calls' thread is held up for a minute does not keep
	// the call until that thread sees it.
	for levels in [&early, &late] {
		levels.heard(0.0, 0.0, at(1));
	}
	assert_eq!(over(&early, 61), Some(NO_MICROPHONE));

	// One just before that thread goes on keeps the call for what is left of
	// its time.
	late.heard(0.0, 0.0, at(60));
	assert_eq!(over(&late, 61), None);
	assert_eq!(over(&late, 79), None);
	assert_eq!(over(&late, 80), Some(NO_MICROPHONE));

	// Those that keep coming keep the call for as long as they do. Silence is
	// what a muted microphone reports.
	for seconds in (0..=100).step_by(10) {
		steady.heard(0.0, 0.0, at(seconds));
		assert_eq!(over(&steady, seconds + 19), None);
	}
	assert_eq!(over(&steady, 120), Some(NO_MICROPHONE));
}

/// An answer may come after the limit, as long as nothing ended the call.
#[test]
fn an_answer_keeps_a_call_past_its_limit() {
	let rig = rig();
	let _news = rig.running();
	let levels = rig.levels().expect("the call runs");
	let offered = Instant::now();
	let unanswered = Duration::from_secs(90);
	let over =
		|seconds| levels.over(offered, offered + Duration::from_secs(seconds), None, unanswered);
	assert_eq!(over(89), None);
	assert_eq!(over(90), Some(NOT_ANSWERED));

	rig.ask(1, LiveAsk::Answer { sdp: "answer".to_owned() });
	assert_eq!(over(90), None);
	assert_eq!(over(9000), None);
}

/// The limit passed, as the call's levels saw before they locked the calls.
/// The answer locks them too: whichever comes first has the call.
#[test]
fn the_first_of_an_answer_and_its_limit_has_the_call() {
	let told = ended_with(NOT_ANSWERED);
	let refused = answered(1, LiveOp::Answer, Some(NO_CALL));
	for in_time in [true, false] {
		let rig = rig();
		let _news = rig.running();
		let levels = rig.levels().expect("the call runs");
		let (calls, key) = (Arc::downgrade(&rig.live.calls), rig.key());
		let offered = Instant::now();
		let over = |levels: &Levels| levels.over(offered, offered + UNANSWERED, None, UNANSWERED);
		assert_eq!(over(&levels), Some(NOT_ANSWERED));
		let ends = || {
			let still = |levels: &Levels| over(levels).is_some();
			fail_if(&calls, &key, &rig.client, NOT_ANSWERED.to_owned(), still);
		};
		let answers = || rig.ask(1, LiveAsk::Answer { sdp: "answer".to_owned() });

		if in_time {
			answers();
			ends();
		} else {
			ends();
			answers();
		}
		// Both locked the calls on this thread: who has the call is settled.
		assert_eq!(rig.levels().is_some(), in_time);
		assert_eq!(rig.count(&refused), usize::from(!in_time));
		if in_time {
			// Only a call that still runs tells its program of this.
			let held_up = hold_up();
			let reported = rig.report(&levels);
			drop(held_up);
			assert_eq!(rig.event(), reported);
		} else {
			assert_eq!(rig.end(), told);
		}
		assert_eq!(rig.count(&told), usize::from(!in_time));
	}
}

/// The call's own levels saw the limit pass, and wait for the calls' lock. An
/// answer that has it by then keeps the call: they look again. One that comes
/// after them finds no call.
#[test]
fn an_answer_and_its_limit_do_not_both_have_the_call() {
	let told = ended_with(NOT_ANSWERED);
	let refused = answered(1, LiveOp::Answer, Some(NO_CALL));
	for in_time in [true, false] {
		let rig = rig();
		let _news = rig.running();
		let levels = rig.levels().expect("the call runs");
		let shared = &rig.live.calls;
		let (weak, key) = (Arc::downgrade(shared), rig.key());
		let calls = shared.lock();
		report_levels(&weak, &rig.client, &key, &levels, None, Duration::ZERO);
		// They take a share in the calls only once they saw the limit pass, to
		// end one, and get no further than the lock.
		while Arc::strong_count(shared) == 1 {
			std::thread::sleep(Duration::from_millis(2));
		}
		// What an answer does while it has the lock.
		levels.answered.store(in_time, Ordering::Relaxed);
		// Told of once they had the lock, if the call still runs: it shows then
		// whether they ended it all the same.
		let reported = rig.report(&levels);
		drop(calls);

		if in_time {
			assert_eq!(rig.event(), reported, "the limit ended an answered call");
			assert!(rig.hosted().is_some(), "the limit ended an answered call");
		} else {
			assert_eq!(rig.end(), told);
			assert!(rig.hosted().is_none());
			rig.ask(1, LiveAsk::Answer { sdp: "answer".to_owned() });
			assert_eq!(rig.count(&refused), 1);
		}
	}
}

/// omp gives a call up whose user takes long to allow the microphone.
#[test]
fn a_desktop_call_ends_without_an_answer() {
	let told = ended_with(NOT_ANSWERED);
	let (rig, hosted) = desktop();
	rig.starts.send(Box::new(|| ())).unwrap();
	assert_eq!(rig.end(), told);
	assert!(hosted.peer.is_closing());

	rig.fail();
	watch();
	assert_eq!(*rig.sent.lock(), [offered(), told]);
}

/// A desktop's microphone may deliver nothing for a while. A phone's call
/// would end by that in the time this watches.
#[test]
fn an_answered_desktop_call_goes_on_without_its_microphone() {
	let (rig, _hosted) = desktop();
	let (live, client) = (rig.live.clone(), rig.client.clone());
	// The answer is the calls' thread's next turn after the offer: it comes
	// before that thread first looks at the limits, however long it pauses.
	let answers = move || {
		stencil_os::io(Qos::Interactive).spawn(async move {
			let call = (1, "c".to_owned(), client.conn_id());
			let ask = LiveAsk::Answer { sdp: "answer".to_owned() };
			live.call(HOST, &client, call, ask, &media());
		});
	};
	rig.starts.send(Box::new(answers)).unwrap();
	assert_eq!(rig.reply(1, LiveOp::Offer), offered());
	watch();
	assert!(rig.hosted().is_some(), "the call ended");
}

/// A desktop's system may hold an open until the user answers its question,
/// and nothing there says that a microphone is open.
#[test]
fn a_desktop_call_ends_whatever_the_microphone_opener_does() {
	let (rig, hosted) = desktop();
	let _opening = opening();
	rig.starts.send(Box::new(|| ())).unwrap();
	assert_eq!(rig.end(), ended_with(NOT_ANSWERED));
	assert!(hosted.peer.is_closing());
}
