//! What a pane's program asks of its user, read from its terminal alone.
//!
//! A window turns it into its needs-attention inbox
//! ([`crate::session::Session`], [`Alert`]) and the session daemon into
//! what it tells the clients following it ([`crate::daemon`]), so both
//! read a program the same way: its status reports (OSC 7501), a
//! notification (OSC 9/99/777) from a program that reports none, and the
//! structured approval it waits on (an omp tool asking), with the event
//! that answers it from outside its own buttons ([`Approval::event`]): a
//! notification's, or a phone's Lock Screen through the daemon.

mod lookalikes;

use std::{borrow::Cow, ops::ControlFlow};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stencil_term::{
	Notification, Screen, SurfaceId,
	status::{Record, Records, State, invisible},
	surface::{Document, Kind, Node},
};
use stencil_ui::text::{HiddenText, marked};
use tern_surface::{
	irc,
	kinds::{el, list, tool},
	props::Props,
	text::{self, Span},
	tokens,
	view::click_event,
};

use crate::{
	agent_snapshot::{edit_stat, find_node, node_text, role, short_question, summarize_question},
	inbox::without_icons,
	session::Alert,
};

/// Maximum number of answer options offered directly on a Lock Screen or
/// Live Update.
pub const MAX_OPTIONS: usize = 3;

/// Columns ([`columns`]) sure to fit on a line of the Lock Screen's question on
/// the narrowest phone, at the largest text its answers show with.
const LOCK_LINE: usize = 23;

/// Columns sure to fit on the smaller line under it, which the time waited
/// shares.
const LOCK_DETAIL: usize = 20;

/// Columns ([`columns`]) of the line a notification's buttons share, by the
/// width of a Windows toast (364 px) and of GNOME's notifications (34 em).
const BUTTON_LINE: usize = if cfg!(windows) { 45 } else { 51 };

/// The first and the last character of each range past ASCII known to be no
/// wider than two digits, and to draw something. `HeadsUp.KNOWN` on Android
/// lists the same.
const KNOWN: &[(char, char)] = &[
	// Latin, Greek and Cyrillic; not the soft hyphen, which hides.
	('\u{a1}', '\u{ac}'),
	('\u{ae}', '\u{17f}'),
	('\u{218}', '\u{21b}'),
	('\u{386}', '\u{38a}'),
	('\u{38c}', '\u{38c}'),
	('\u{38e}', '\u{3a1}'),
	('\u{3a3}', '\u{3ce}'),
	('\u{400}', '\u{45f}'),
	('\u{490}', '\u{4ff}'),
	('\u{1ea0}', '\u{1ef9}'),
	// Hebrew, Arabic, Devanagari and Thai.
	('\u{5be}', '\u{5be}'),
	('\u{5d0}', '\u{5ea}'),
	('\u{60c}', '\u{60c}'),
	('\u{61b}', '\u{61b}'),
	('\u{61f}', '\u{61f}'),
	('\u{620}', '\u{652}'),
	('\u{660}', '\u{669}'),
	('\u{66e}', '\u{6d3}'),
	('\u{6f0}', '\u{6f9}'),
	('\u{900}', '\u{97f}'),
	('\u{e01}', '\u{e3a}'),
	('\u{e3f}', '\u{e5b}'),
	// Chinese, Japanese and Korean.
	('\u{3001}', '\u{3002}'),
	('\u{3008}', '\u{3011}'),
	('\u{3041}', '\u{3096}'),
	('\u{30a1}', '\u{30fe}'),
	('\u{3400}', '\u{4dbf}'),
	('\u{4e00}', '\u{9fff}'),
	('\u{ac00}', '\u{d7a3}'),
	('\u{ff01}', '\u{ff5e}'),
	// Dashes, quotes, bullet, ellipsis, euro and minus.
	('\u{2013}', '\u{2014}'),
	('\u{2018}', '\u{201e}'),
	('\u{2022}', '\u{2022}'),
	('\u{2026}', '\u{2026}'),
	('\u{20ac}', '\u{20ac}'),
	('\u{2212}', '\u{2212}'),
];

/// The width of `text` in a proportional face, at most: one column for what is
/// no wider than a digit, two for what is known to be no wider than two
/// ([`KNOWN`]). `None` with any other character, which may be of any width or
/// draw nothing: such a text never counts as fitting. `HeadsUp.columns` on
/// Android counts the same.
fn columns(text: &str) -> Option<usize> {
	text
		.chars()
		.map(|c| match c {
			'm' | 'w' | '@' | '%' | '&' | '+' | '=' | '<' | '>' | '~' | '#' => Some(2),
			' '..='?' | '['..='}' => Some(1),
			'A'..='Z' => Some(2),
			_ => KNOWN
				.iter()
				.any(|&(first, last)| (first..=last).contains(&c))
				.then_some(2),
		})
		.sum()
}

/// Whether the answers `labels` that differ as spelled also do as drawn: none
/// has a Hebrew or Arabic character, or all have nothing but those and
/// punctuation.
///
/// Beside such letters, others, digits and brackets are drawn in an order of
/// their own: `v`, `1`, alef and `v`, alef, `1` look the same.
fn read_one_way(labels: &[impl AsRef<str>]) -> bool {
	let rtl = |c: char| matches!(c, '\u{590}'..='\u{6ff}');
	let mut chars = labels.iter().flat_map(|label| label.as_ref().chars());
	!chars.clone().any(rtl)
		|| chars.all(|c| {
			rtl(c) && !c.is_numeric()
				|| matches!(c, ' ' | '!' | ',' | '-' | '.' | '/' | ':' | '?' | '…' | '\u{200c}')
		})
}

/// Whether the answers `labels` each say something and are sure to show whole
/// on a line of `line` columns, no two looking the same ([`lookalikes`],
/// [`read_one_way`]). A non-joiner between two Arabic letters, as Persian
/// spells, draws nothing and takes no room; any other hidden character does not
/// fit.
fn labels_fit(labels: &[impl AsRef<str>], line: usize) -> bool {
	if !read_one_way(labels) {
		return false;
	}
	let arabic = |c: Option<char>| c.is_some_and(|c| matches!(c, '\u{620}'..='\u{6d3}'));
	let mut drawn = Vec::with_capacity(labels.len());
	for label in labels.iter().map(AsRef::as_ref) {
		let mut text = String::with_capacity(label.len());
		let mut rest = label.chars();
		while let Some(c) = rest.next() {
			if c != '\u{200c}' || !arabic(text.chars().next_back()) || !arabic(rest.clone().next()) {
				text.push(c);
			}
		}
		if text.trim().is_empty() || !fits(&text, line) {
			return false;
		}
		let looks = lookalikes::skeleton(&text);
		if drawn.contains(&looks) {
			return false;
		}
		drawn.push(looks);
	}
	true
}

/// Whether a notification's buttons `labels` are each likely to show whole on
/// the one line Windows and Linux give them, and tell apart ([`labels_fit`]).
///
/// Always elsewhere: Android measures them itself, and the others list them.
/// Counted at the systems' own text sizes, with an equal share of
/// [`BUTTON_LINE`] for each, of which the space around a label takes three
/// columns.
pub fn buttons_fit(labels: &[&str]) -> bool {
	!cfg!(any(windows, target_os = "linux"))
		|| labels_fit(labels, (BUTTON_LINE / labels.len().max(1)).saturating_sub(3))
}

/// Whether `text` is sure to show whole on a line of `line` columns.
pub fn fits(text: &str, line: usize) -> bool {
	columns(text).is_some_and(|columns| columns <= line)
}

/// Whether a notification's `title` and `subtitle` are each sure to keep to
/// one line, the title's shared with the time: a longer one may wrap and take
/// the room of what is said below.
pub fn heads_fit(title: &str, subtitle: Option<&str>) -> bool {
	let joined = |subtitle: &str| {
		// Linux says both on one line, a dash between them.
		!cfg!(target_os = "linux")
			|| columns(title)
				.zip(columns(subtitle))
				.is_some_and(|(title, subtitle)| title + 4 + subtitle <= LOCK_LINE)
	};
	fits(title, LOCK_DETAIL)
		&& subtitle.is_none_or(|subtitle| fits(subtitle, LOCK_LINE) && joined(subtitle))
}

/// Whether `text` is sure to show whole in two lines of [`LOCK_LINE`] columns:
/// a Lock Screen's question, or all a notification says. More than one space
/// between words, or a line break, is not.
pub fn in_two_lines(text: &str) -> bool {
	let (mut lines, mut used) = (1, 0);
	for word in text.split(' ') {
		let Some(word) = columns(word).filter(|word| (1..=LOCK_LINE).contains(word)) else {
			return false;
		};
		if used > 0 && used + 1 + word > LOCK_LINE {
			lines += 1;
			used = word;
		} else {
			used += usize::from(used > 0) + word;
		}
	}
	lines <= 2
}

/// What a pane's program is doing, as far as its user is concerned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttentionState {
	/// At rest, or it never said.
	#[default]
	Idle,
	/// It says it works (OSC 7501 `working`).
	Working,
	/// It waits on the user: it says it is blocked (OSC 7501 `blocked`),
	/// or, not reporting its status, sent a notification (OSC 9/99/777).
	Waiting,
	/// It says it finished a piece of work (OSC 7501 `done`).
	Finished,
	/// It says it failed and stopped (OSC 7501 `error`).
	Failed,
}

impl AttentionState {
	/// The state of a program whose terminal's current status record
	/// (`stencil_term::Event::Status`) says `state`; `None`: no record.
	pub const fn of(state: Option<State>) -> Self {
		match state {
			Some(State::Blocked) => Self::Waiting,
			Some(State::Done) => Self::Finished,
			Some(State::Error) => Self::Failed,
			Some(state) if state.under_way() => Self::Working,
			_ => Self::Idle,
		}
	}

	/// Its name to scripts, one of those `tern agents` and
	/// `cx.agents:list()` give an agent: a program that finished or failed is
	/// idle again.
	pub const fn agent_state(self) -> &'static str {
		match self {
			Self::Working => "working",
			Self::Waiting => "waiting_input",
			Self::Idle | Self::Finished | Self::Failed => "idle",
		}
	}

	/// How the work of a program idle again ended, when it said so.
	pub const fn outcome(self) -> Option<&'static str> {
		match self {
			Self::Finished => Some("done"),
			Self::Failed => Some("error"),
			Self::Idle | Self::Working | Self::Waiting => None,
		}
	}

	/// The state a notification from the program of `screen` puts it in:
	/// waiting, unless the program reports its status, which then says when
	/// it waits or finished (its notices only repeat it).
	pub fn of_notice(screen: &Screen) -> Option<Self> {
		(!screen.status().reported()).then_some(Self::Waiting)
	}

	/// The inbox alert a program entering it raises; `None` when it does
	/// not call for its user.
	pub const fn alert(self) -> Option<Alert> {
		match self {
			Self::Waiting => Some(Alert::Waiting),
			Self::Finished => Some(Alert::Finished),
			Self::Failed => Some(Alert::Failed),
			Self::Idle | Self::Working => None,
		}
	}
}

/// What a status record says, as the Agents widget and the tab lists show
/// it: its message, else its title (a background job's child record carries
/// only a title); `None` when both are blank.
pub fn record_text(record: &Record) -> Option<&str> {
	record
		.msg
		.as_deref()
		.or(record.title.as_deref())
		.map(str::trim)
		.filter(|text| !text.is_empty())
}

/// What `read` takes from `records` in `state`: from the root record (the
/// program itself), else from the most recently updated child that has it.
pub fn read_first<'a, T>(
	records: &'a Records,
	state: State,
	read: impl Fn(&'a Record) -> Option<T>,
) -> Option<T> {
	let mut first = First::NONE;
	for record in records.iter().filter(|r| r.state == state) {
		first.offer(record, read(record));
	}
	first.value
}

/// What [`read_first`] holds of the records seen so far, least recently
/// updated first.
struct First<T> {
	value: Option<T>,
	/// It is the root record's, which no child's replaces.
	root:  bool,
}

impl<T> First<T> {
	const NONE: Self = Self { value: None, root: false };

	/// Takes what `record` has, when it has any and comes first.
	fn offer(&mut self, record: &Record, value: Option<T>) {
		if value.is_some() && !self.root {
			*self = Self { value, root: record.id.is_empty() };
		}
	}
}

/// Whether a program of `records` works without saying at what itself, so
/// that the step its chat shows speaks for it. A job's text is not its own.
pub fn works_silently(records: &Records) -> bool {
	records.current().is_some_and(|r| r.state == State::Working)
		&& records
			.get("")
			.is_none_or(|root| root.state == State::Working && record_text(root).is_none())
}

/// A hash of all a tab's line and mark can read of `records` ([`read_first`],
/// [`works_silently`], [`Records::reported`]), 0 without any: what else a
/// report updates (progress, tokens) leaves it be.
pub fn line_hash(records: &Records) -> u64 {
	if records.is_empty() {
		return 0;
	}
	let mut states = [State::Blocked, State::Error, State::Working, State::Done]
		.map(|state| (state, false, First::NONE, First::NONE));
	for record in records.iter() {
		let held = states.iter_mut().find(|(state, ..)| *state == record.state);
		if let Some((_, any, text, blocker)) = held {
			*any = true;
			text.offer(record, record_text(record));
			blocker.offer(record, record.blocker);
		}
	}
	let read = states.map(|(_, any, text, blocker)| (any, text.value, blocker.value));
	stencil_hash::hash((records.reported(), works_silently(records), read))
}

/// Most bytes of a [`OneLine`], as of a status report's message: a notice and
/// a chat's text have no such limit of their own.
pub(crate) const LINE_LIMIT: usize = 2048;

/// Text on one line, taken piece by piece: whitespace and control characters
/// collapsed to single spaces, invisible formatting dropped, as status reports
/// arrive, and cut with `…` at [`LINE_LIMIT`].
#[derive(Default)]
pub struct OneLine {
	text: String,
	/// A space goes before the next character.
	gap:  bool,
}

impl OneLine {
	/// Adds `text`; breaks once the line is full, after which it takes no
	/// more.
	pub fn push(&mut self, text: &str) -> ControlFlow<()> {
		self
			.text
			.reserve(text.len().min(LINE_LIMIT - self.text.len()));
		for c in text.chars().filter(|&c| !invisible(c)) {
			if c.is_whitespace() || c.is_control() {
				self.gap = !self.text.is_empty();
				continue;
			}
			let gap = std::mem::take(&mut self.gap);
			if self.text.len() + usize::from(gap) + c.len_utf8() > LINE_LIMIT - '…'.len_utf8() {
				self.text.push('…');
				return ControlFlow::Break(());
			}
			if gap {
				self.text.push(' ');
			}
			self.text.push(c);
		}
		ControlFlow::Continue(())
	}

	/// The line.
	pub fn finish(self) -> String {
		self.text
	}
}

/// `text` as [`OneLine`].
pub fn one_line(text: &str) -> String {
	let mut line = OneLine::default();
	let _ = line.push(text);
	line.finish()
}

/// A status report's task label and message for inboxes and notifications;
/// an unlabeled child uses its id so its work can be distinguished.
pub fn status_text(record: Record) -> String {
	let label = record
		.title
		.or_else(|| (!record.id.is_empty()).then_some(record.id));
	match (label, record.msg) {
		(Some(mut label), Some(message)) => {
			label.push_str(": ");
			label.push_str(&message);
			label
		},
		(Some(label), None) => label,
		(None, message) => message.unwrap_or_default(),
	}
}

/// `text` for where no style marks the characters that hide in it: a system
/// notification, a Lock Screen, a toast, the tray's menu ([`marked`]).
pub fn shown(text: String) -> String {
	match marked(&text, HiddenText::Mark) {
		Cow::Owned(marked) => marked,
		Cow::Borrowed(_) => text,
	}
}

/// A notification's headline and what stands under it: its title and body,
/// or the body alone when it has no title, as they were sent.
pub fn notice_text(notification: Notification) -> (String, String) {
	if notification.title.is_empty() {
		(notification.body, String::new())
	} else {
		(notification.title, notification.body)
	}
}

/// A notification's headline `text` and what stands under it (`sub`,
/// [`notice_text`]) as the one line said of a pane waiting on it.
pub fn notice_line(text: &str, sub: &str) -> String {
	if sub.is_empty() {
		text.to_owned()
	} else {
		format!("{text}: {sub}")
	}
}

/// A structured tool approval carried on the daemon attention wire protocol
/// (`PaneSummary.approval`): an omp tool node with `status:"ask"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
	/// Its surface.
	pub surface: String,
	/// The asking node.
	pub node:    String,
	/// It offers scopes (once, this session, always).
	pub scopes:  bool,
}

impl Approval {
	/// The action event `answer` sends, as the approval's own buttons do.
	#[must_use]
	pub fn event(&self, answer: Answer) -> Value {
		let (act, value) = match (answer, self.scopes) {
			(Answer::Deny, true) => ("deny", Some("once")),
			(Answer::Deny, false) => ("deny", None),
			(Answer::Once | Answer::Option(_), true) => ("allow", Some("once")),
			(Answer::Session, true) => ("allow", Some("session")),
			(Answer::Once | Answer::Session | Answer::Option(_), false) => ("allow", None),
		};
		let mut ev = json!({ "ev": "action", "sf": self.surface, "id": self.node, "act": act });
		if let Some(value) = value {
			ev["value"] = json!(value);
		}
		ev
	}
}

/// What kind of user prompt an agent is waiting on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
	/// Tool execution / file edit / command approval.
	#[default]
	Permission,
	/// A question with options or free text.
	Question,
	/// Approval of an implementation plan.
	Plan,
}

impl AskKind {
	/// Wire string representation.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Permission => "permission",
			Self::Question => "question",
			Self::Plan => "plan",
		}
	}
}

/// How an answer from a notification or Lock Screen is delivered back into a
/// waiting surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptAction {
	/// Display-only prompt (no safe single-tap Lock Screen action).
	DisplayOnly,
	/// Tool node with `status: "ask"` (`confirm: "scopes"` when scoped).
	ToolApproval {
		/// Surface id carrying the asking node.
		surface: String,
		/// Node id of the asking tool.
		node:    String,
		/// Whether the tool accepts `once` / `session` scopes.
		scopes:  bool,
	},
	/// `omp.overlay.permission`, whose options are the buttons of its action
	/// row (clicking one picks it).
	PermissionOverlay {
		/// Surface id carrying the permission overlay.
		surface: String,
		/// What its option buttons send when clicked, trailing first (the
		/// default answer first; up to [`MAX_OPTIONS`] from [`prompt`]).
		options: Vec<Value>,
		/// What the default (accent) button sends, an allow.
		allow:   Option<Value>,
		/// What the button Esc picks (`deny`) sends, a reject.
		deny:    Option<Value>,
	},
	/// Single-choice `omp.overlay.ask` (`select` picks a radio row, then
	/// clicking submit finishes the sheet).
	AskOverlay {
		/// Surface id carrying the ask overlay.
		surface:    String,
		/// Node id of the `omp.ask.options` list.
		list_id:    String,
		/// Node ids of its selectable option rows (up to [`MAX_OPTIONS`] from
		/// [`prompt`]).
		option_ids: Vec<String>,
		/// What the submit action button sends when clicked.
		submit:     Value,
		/// What the cancel/decline action button sends, if there is one.
		cancel:     Option<Value>,
	},
	/// Single-choice `Kind::Questions` step (`change` picks the value, then
	/// `submit` or `next` where it has them).
	Questions {
		/// Surface id carrying the questionnaire node.
		surface:       String,
		/// Node id of the `Kind::Questions` node.
		node_id:       String,
		/// Question item id at the active step.
		item_id:       String,
		/// Wire values of its choices (up to [`MAX_OPTIONS`] from [`prompt`]).
		choice_values: Vec<String>,
		/// Answers already recorded on the questionnaire.
		answers:       Map<String, Value>,
		/// Whether this is the final step (send `submit` instead of `next`).
		is_last:       bool,
		/// Whether it draws no Next or Submit (the `inline` look): a choice sends
		/// its `change` alone.
		inline:        bool,
	},
	/// `omp.overlay.planReview` with explicit approve/deny button nodes.
	PlanReview {
		/// Surface id carrying the plan review overlay.
		surface: String,
		/// What the approve action button sends when clicked, if there is one.
		approve: Option<Value>,
		/// What the deny/reject action button sends, if there is one.
		deny:    Option<Value>,
	},
}

/// What a program asked, in the words it sent.
///
/// Two requests may read the same once shown: hidden characters become markers
/// ([`marked`]) that a program can also spell out, and long texts are cut. So a
/// [`Prompt`] has this beside what it shows, and equal prompts are one request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
	/// The surface it was asked on: a later one may have the same id.
	surface:  Option<SurfaceId>,
	/// The question; an approval's title and target first.
	question: Vec<String>,
	/// What stands under it.
	detail:   Option<String>,
	/// The answers' labels.
	options:  Vec<String>,
}

/// A structured prompt a program waits on (tool approval, permission sheet,
/// question overlay, questionnaire, or plan review), carrying its summarized
/// headline, compact chip text, optional choice labels, and how to deliver an
/// answer back to its surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
	/// Permission, question, or plan review.
	pub kind:    AskKind,
	/// Summarized single-line question or approval headline.
	pub text:    String,
	/// Ultra-short (≤13 char) label for the Dynamic Island and status chip.
	pub short:   String,
	/// Optional subtitle (context description or `+a −r` diff stat).
	pub detail:  Option<String>,
	/// Choice button labels for option-based prompts; empty for classic
	/// Allow / Deny tool approvals.
	pub options: Vec<String>,
	/// Whether a classic tool approval offers session scope.
	pub scopes:  bool,
	/// Whether [`Self::text`], [`Self::detail`] and [`Self::options`] say all an
	/// answer agrees to, as it was sent: nothing cut or left out, no further
	/// answer, and no command, diff or plan beside them.
	pub whole:   bool,
	/// What was asked, as it was sent.
	pub request: Request,
	/// How to deliver an answer into the program's TSP surface.
	pub action:  PromptAction,
}

impl Prompt {
	/// Whether `other` asks the same: the answers it recorded and what it
	/// says beside the question may differ.
	pub fn asks_same(&self, other: &Self) -> bool {
		self.request.surface == other.request.surface
			&& self.request.question == other.request.question
			&& self.request.options == other.request.options
			&& match (&self.action, &other.action) {
				(
					PromptAction::Questions { surface, node_id, item_id, .. },
					PromptAction::Questions {
						surface: other_surface,
						node_id: other_node,
						item_id: other_item,
						..
					},
				) => (surface, node_id, item_id) == (other_surface, other_node, other_item),
				(action, other) => action == other,
			}
	}
}

/// An answer to a [`Prompt`] given outside its own buttons: on a
/// notification, or on a phone's Lock Screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
	/// Allow only this time.
	Once,
	/// Allow for this session.
	Session,
	/// Deny / cancel.
	Deny,
	/// Pick choice N (from 0) of a question or permission overlay; a Lock
	/// Screen's or notification's are `opt:0`..`opt:3`.
	Option(u8),
}

impl Answer {
	/// The answer button `action` gives (`allow-once`, `allow-session`,
	/// `deny`, `opt:0`..`opt:3`); `None` for any other, which answers nothing.
	#[must_use]
	pub fn of(action: &str) -> Option<Self> {
		match action {
			"allow-once" => Some(Self::Once),
			"allow-session" => Some(Self::Session),
			"deny" => Some(Self::Deny),
			"opt:0" => Some(Self::Option(0)),
			"opt:1" => Some(Self::Option(1)),
			"opt:2" => Some(Self::Option(2)),
			"opt:3" => Some(Self::Option(3)),
			_ => None,
		}
	}

	/// Its button's action, as [`Answer::of`] reads it and an answer from a
	/// phone says it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Once => "allow-once",
			Self::Session => "allow-session",
			Self::Deny => "deny",
			Self::Option(0) => "opt:0",
			Self::Option(1) => "opt:1",
			Self::Option(2) => "opt:2",
			Self::Option(_) => "opt:3",
		}
	}
}

impl Prompt {
	/// Whether this prompt can be answered directly from a Lock Screen or
	/// notification.
	#[must_use]
	pub const fn answerable(&self) -> bool {
		!matches!(self.action, PromptAction::DisplayOnly)
	}

	/// Whether a Lock Screen may answer it: only one it says whole, where all of
	/// that is sure to fit beside the buttons (iOS cuts a question after two
	/// lines, its detail and each answer after one). Any other is answered in
	/// Tern.
	#[must_use]
	pub fn answers_on_lock_screen(&self) -> bool {
		let label = match self.options.len() {
			0 | 1 => LOCK_LINE,
			2 => 12,
			_ => 7,
		};
		self.answerable()
			&& self.whole
			&& in_two_lines(&self.text)
			&& self
				.detail
				.as_ref()
				.is_none_or(|detail| fits(detail, LOCK_DETAIL))
			&& labels_fit(&self.options, label)
	}

	/// Whether this prompt is a classic tool approval (`allow-once` / `deny`
	/// with optional session scope) suitable for OS notification buttons.
	#[must_use]
	pub const fn is_tool_approval(&self) -> bool {
		matches!(self.action, PromptAction::ToolApproval { .. })
	}

	/// Extracts the wire [`Approval`] when this prompt is a classic tool
	/// approval.
	#[must_use]
	pub fn tool_approval(&self) -> Option<Approval> {
		match &self.action {
			PromptAction::ToolApproval { surface, node, scopes } => {
				Some(Approval { surface: surface.clone(), node: node.clone(), scopes: *scopes })
			},
			_ => None,
		}
	}

	/// The TSP surface event(s) that deliver `answer` into the waiting
	/// surface. Empty when `answer` does not apply to this prompt.
	#[must_use]
	pub fn events(&self, answer: Answer) -> Vec<Value> {
		match &self.action {
			PromptAction::DisplayOnly => Vec::new(),
			PromptAction::ToolApproval { surface, node, scopes } => {
				let (act, value) = match (answer, *scopes) {
					// Every button sends the scope picked, at first the first.
					(Answer::Deny, true) => ("deny", Some("once")),
					(Answer::Deny, false) => ("deny", None),
					(Answer::Once, true) => ("allow", Some("once")),
					(Answer::Session, true) => ("allow", Some("session")),
					(Answer::Once | Answer::Session, false) => ("allow", None),
					(Answer::Option(_), _) => return Vec::new(),
				};
				let mut ev = json!({ "ev": "action", "sf": surface, "id": node, "act": act });
				if let Some(value) = value {
					ev["value"] = json!(value);
				}
				vec![ev]
			},
			PromptAction::PermissionOverlay { surface, options, allow, deny } => {
				let button = match answer {
					Answer::Option(i) => options.get(usize::from(i)),
					Answer::Once | Answer::Session => allow.as_ref(),
					Answer::Deny => deny.as_ref(),
				};
				press(surface, button)
			},
			PromptAction::AskOverlay { surface, list_id, option_ids, submit, cancel } => {
				match answer {
					Answer::Option(i) => option_ids
						.get(usize::from(i))
						.map(|item| {
							let mut events =
								vec![json!({ "ev": "select", "sf": surface, "id": list_id, "item": item })];
							events.extend(press(surface, Some(submit)));
							events
						})
						.unwrap_or_default(),
					Answer::Deny => press(surface, cancel.as_ref()),
					Answer::Once | Answer::Session => Vec::new(),
				}
			},
			PromptAction::Questions {
				surface,
				node_id,
				item_id,
				choice_values,
				answers,
				is_last,
				inline,
			} => {
				let Answer::Option(i) = answer else {
					return Vec::new();
				};
				let Some(val) = choice_values.get(usize::from(i)) else {
					return Vec::new();
				};
				let change = json!({
					"ev": "change",
					"sf": surface,
					"id": node_id,
					"item": item_id,
					"value": val,
				});
				if *inline {
					return vec![change];
				}
				let step = if *is_last {
					let mut merged = answers.clone();
					merged.insert(item_id.clone(), Value::String(val.clone()));
					json!({
						"ev": "action",
						"sf": surface,
						"id": node_id,
						"act": "submit",
						"value": merged,
					})
				} else {
					json!({
						"ev": "action",
						"sf": surface,
						"id": node_id,
						"act": "next",
						"item": item_id,
					})
				};
				vec![change, step]
			},
			PromptAction::PlanReview { surface, approve, deny } => match answer {
				Answer::Once | Answer::Session => press(surface, approve.as_ref()),
				Answer::Deny => press(surface, deny.as_ref()),
				Answer::Option(_) => Vec::new(),
			},
		}
	}
}

/// The event that presses `button` ([`click_event`]) on surface `surface`; none
/// without a button.
fn press(surface: &str, button: Option<&Value>) -> Vec<Value> {
	button
		.map(|click| {
			let mut event = click.clone();
			event["sf"] = json!(surface);
			event
		})
		.into_iter()
		.collect()
}

/// The structured prompt the program of `screen` waits on, if any: a tool
/// approval (`status:"ask"`), a permission overlay (`omp.overlay.permission`),
/// a question overlay (`omp.overlay.ask`), a questionnaire (`Kind::Questions`),
/// or a plan review (`omp.overlay.planReview`). `fallback_msg` supplies text
/// when the asking node itself carries none.
///
/// At most [`MAX_OPTIONS`] options, as a Lock Screen or notification offers
/// them; [`prompt_all`] reads every one.
#[must_use]
pub fn prompt(screen: &Screen, fallback_msg: &str) -> Option<Prompt> {
	read_prompt(screen, fallback_msg, MAX_OPTIONS)
}

/// The structured prompt the program of `screen` waits on, with every option.
///
/// The desktop's needs-you cards ([`crate::needs`]) answer any of them, where
/// a Lock Screen offers the first [`MAX_OPTIONS`] ([`prompt`]). Never
/// [`Prompt::whole`], which is for answers outside Tern: to a card, a prompt
/// that differs in it alone is the same one.
#[must_use]
pub fn prompt_all(screen: &Screen, fallback_msg: &str) -> Option<Prompt> {
	let mut prompt = read_prompt(screen, fallback_msg, usize::MAX)?;
	prompt.whole = false;
	Some(prompt)
}

/// [`prompt`] offering at most `cap` options, what it shows marking the
/// characters that hide ([`marked`]); answers go by id.
fn read_prompt(screen: &Screen, fallback_msg: &str, cap: usize) -> Option<Prompt> {
	let surface = screen.surfaces().live()?;
	let mut prompt = find_prompt(surface.id(), surface.doc(), fallback_msg, cap)?;
	prompt.request.surface = Some(surface.key());
	// Its program would never read an answer.
	if !surface.listens() {
		prompt.whole = false;
		prompt.action = PromptAction::DisplayOnly;
	}
	// A surface shows the question and its detail without icons.
	prompt.whole &= [Some(&prompt.text), prompt.detail.as_ref()]
		.into_iter()
		.flatten()
		.all(|text| without_icons(text.clone()) == *text);
	let shown = [&mut prompt.text, &mut prompt.short]
		.into_iter()
		.chain(&mut prompt.detail)
		.chain(&mut prompt.options);
	for text in shown {
		if let Cow::Owned(marked) = marked(text, HiddenText::Mark) {
			*text = marked;
		}
	}
	Some(prompt)
}

/// The first question surface `sf` asks in its document `doc`.
fn find_prompt(sf: &str, doc: &Document, fallback_msg: &str, cap: usize) -> Option<Prompt> {
	// 1. Classic tool approval (`status: "ask"`).
	if let Some(p) = find_tool_approval(doc, sf, fallback_msg) {
		return Some(p);
	}
	// 2. Asking sheets: the modal overlays in `layer`, then the questions
	// docked over the composer in `dock` (the whole doc without regions).
	let regions: Vec<&Node> = ["layer", "dock"]
		.into_iter()
		.filter_map(|id| doc.get(id))
		.collect();
	let scopes = if regions.is_empty() {
		vec![doc.root()]
	} else {
		regions
	};
	for scope in scopes {
		if let Some(p) = find_overlay_prompt(doc, scope, sf, fallback_msg, cap) {
			return Some(p);
		}
	}
	// 3. Inline `Kind::Questions` questionnaire anywhere in the live surface.
	find_questions_prompt(doc, doc.root(), sf, cap)
}

/// What a text prop's `value` says, as its kind draws it: a string or spans.
/// Empty without one; `None` for one that does not read, or that draws more
/// than its text (a link, a tooltip, a source, struck or hidden words).
fn read_text(value: Option<&Value>) -> Option<String> {
	let value = value.unwrap_or(&Value::Null);
	let reads = match value {
		Value::Null | Value::String(_) => true,
		Value::Array(spans) => spans
			.iter()
			.all(|span| span.is_string() || span.as_object().is_some_and(is_plain)),
		_ => false,
	};
	reads.then(|| text::plain(&Span::parse(value)))
}

/// The span styles that only colour or weigh words. Any other changes how
/// they read (struck, hidden, a glyph, a keycap) or may.
const PLAIN: &[&str] = &[
	"accent", "code", "dim", "em", "error", "info", "ins", "link", "mark", "mono", "muted", "num",
	"path", "pending", "strong", "success", "title", "warning",
];

/// Whether the text span `span` draws its text and nothing else.
fn is_plain(span: &Map<String, Value>) -> bool {
	span.get("t").is_some_and(Value::is_string)
		&& span.iter().all(|(key, value)| match key.as_str() {
			"t" | "fx" => true,
			"s" => value.as_str().is_none_or(|style| {
				tokens::span_classes(style)
					.iter()
					.all(|token| PLAIN.contains(token))
			}),
			_ => value.is_null(),
		})
}

/// Whether `msg` says `name` as words of its own, not inside another.
fn names(msg: &str, name: &str) -> bool {
	let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
	msg.match_indices(name).any(|(at, _)| {
		!word(msg[..at].chars().next_back()) && !word(msg[at + name.len()..].chars().next())
	})
}

/// Whether the approval of `node` offers an answer beside those a Lock Screen
/// and a notification do: Allow and Deny, with scopes Once and Session in
/// Allow's place.
fn offers_more(node: &Node) -> bool {
	let p = Props(node.props());
	let ask = p.obj("ask");
	let scopes = ask.map_or_default(|ask| ask.arr("scopes"));
	match p.str("confirm") {
		// Without a list of its own it draws Always too.
		Some("scopes") => {
			let is = |scope: &Value, id: &str, labels: [&str; 2]| {
				scope.as_object().is_some_and(|scope| {
					says_only(scope, &["id", "label"])
						&& Props(scope).str("id") == Some(id)
						&& scope.get("label").is_none_or(|label| {
							label
								.as_str()
								.is_some_and(|label| label == id || labels.contains(&label))
						})
				})
			};
			!matches!(scopes, [once, session]
				if is(once, "once", ["Once", "Only this time"])
					&& is(session, "session", ["Session", "For this session"]))
		},
		Some("strip") => !scopes.is_empty(),
		// The card of a tool draws Always unless told not to.
		_ => {
			!scopes.is_empty()
				|| node.kind() == Kind::Tool
					&& ask.and_then(|ask| ask.get("always")) != Some(&Value::Bool(false))
		},
	}
}

fn find_tool_approval(doc: &Document, sf: &str, fallback_msg: &str) -> Option<Prompt> {
	let mut stack = vec![doc.root()];
	while let Some(node) = stack.pop() {
		if node.prop("status").and_then(Value::as_str) == Some("ask") {
			let p = Props(node.props());
			let scopes = p.str("confirm") == Some("scopes");
			let (title, target) = (read_text(p.get("title")), read_text(p.get("target")));
			let mut whole = title.is_some() && target.is_some() && doc.children(node).next().is_none();
			let (title, target) = (title.unwrap_or_default(), target.unwrap_or_default());
			let own = text::plain(&p.spans_or_text()).trim().to_owned();
			// The command itself, never a message in its place. Where a message
			// stands in for less, the approval does not say it.
			let raw = if !target.is_empty() {
				format!("{title} {target}?")
			} else if !title.is_empty() {
				if names(fallback_msg, &title) {
					whole = false;
					fallback_msg.to_owned()
				} else {
					format!("{title}?")
				}
			} else if !own.is_empty() {
				own.clone()
			} else if !fallback_msg.is_empty() {
				whole = false;
				fallback_msg.to_owned()
			} else {
				node_text(doc, node)
			};
			let text = summarize_question(&raw, 96);
			let asks = p.obj("ask");
			let ask = |key: &str| asks.and_then(|ask| ask.str(key));
			whole &= says_only(node.props(), &[
				"age",
				"approved",
				"ask",
				"at",
				"badges",
				"collapsed",
				"collapsible",
				"command",
				"confirm",
				"exit",
				"frame",
				"label",
				"md",
				"meta",
				"name",
				"note",
				"preview",
				"spans",
				"status",
				"target",
				"targetKind",
				"text",
				"title",
				"took",
			]) && read_text(p.get("spans")).is_some()
				&& asks.is_none_or(|ask| {
					says_only(ask.0, &["allow", "always", "deny", "scope", "scopes", "text"])
				});
			// The lock screen's buttons say Allow and Deny, or Once and Session.
			whole &= text == raw.trim()
				&& says_no_undrawn(node)
				&& match node.kind() {
					// A tool draws its title and target, some in a way of their own.
					Kind::Tool => !irc::is_tool(node) && !tool::wait_with_details(p),
					Kind::Text => own == text,
					_ => false,
				}
				&& ask("text").is_none_or(|asked| asked.is_empty() || asked == text)
				&& ask("allow").is_none_or(|label| label == "Allow")
				&& ask("deny").is_none_or(|label| label == "Deny")
				// Its own buttons send the scope the program picked.
				&& ask("scope").is_none_or(|scope| scopes && scope == "once")
				&& !offers_more(node)
				&& p
					.str("command")
					.is_none_or(|command| command.is_empty() || command == target)
				&& read_text(p.get("note")).is_some_and(|note| note.trim().is_empty())
				&& p.arr("badges").is_empty()
				&& p.num("exit").is_none_or(|code| code == 0.0)
				&& p.get("approved").is_none_or(Value::is_null);
			// The first line stat shows under the question, any other fact
			// nowhere.
			let mut detail = None;
			let mut stat = None;
			for fact in p.arr("meta") {
				let fact = read_text(Some(fact));
				match fact.as_deref().and_then(edit_stat) {
					Some((a, r)) if detail.is_none() => {
						detail = Some(format!("+{a} −{r}"));
						stat.clone_from(&fact);
					},
					_ => whole &= fact.is_some_and(|fact| fact.trim().is_empty()),
				}
			}
			let short = short_question(AskKind::Permission.as_str(), &text);
			// A command marks the joiners too; the tool's name
			// before it is prose, which some scripts spell with them.
			let text = if !target.is_empty() && p.str("targetKind") == Some("command") {
				let name = if text.starts_with(&title) {
					title.len()
				} else {
					0
				};
				let (name, command) = text.split_at(name);
				format!("{name}{}", marked(command, HiddenText::MarkAll))
			} else {
				text
			};
			// Its buttons add the values of a form around it, which only the view
			// knows, as with any other button (`click_event`).
			let action = if el::form_of(doc, node).is_some() {
				PromptAction::DisplayOnly
			} else {
				PromptAction::ToolApproval {
					surface: sf.to_owned(),
					node: node.id().to_owned(),
					scopes,
				}
			};
			return Some(Prompt {
				kind: AskKind::Permission,
				text,
				short,
				detail,
				options: Vec::new(),
				scopes,
				whole,
				request: Request {
					question: vec![title, target, raw],
					detail: stat,
					..Request::default()
				},
				action,
			});
		}
		stack.extend(doc.children(node));
	}
	None
}

/// What sheet `overlay` asks, summarized, whether that is its question whole,
/// as Tern draws it, and the question as it was sent. `fallback` stands in
/// where the sheet has none that reads, which is never whole.
fn sheet_question(doc: &Document, overlay: &Node, fallback: &str) -> (String, bool, String) {
	let node = find_node(doc, overlay, &|n| role(n) == "omp.ask.question");
	let own = node
		.and_then(|n| only_text(doc, n, &[]))
		.filter(|text| !text.is_empty());
	if let Some(own) = own {
		let text = summarize_question(&own, 96);
		let whole = text == own;
		return (text, whole, own);
	}
	let said = node
		.map(|n| node_text(doc, n))
		.filter(|text| !text.is_empty())
		.unwrap_or_else(|| fallback.to_owned());
	(summarize_question(&said, 96), false, said)
}

fn find_overlay_prompt(
	doc: &Document,
	scope: &Node,
	sf: &str,
	fallback_msg: &str,
	cap: usize,
) -> Option<Prompt> {
	// Permission overlay (`omp.overlay.permission`).
	if let Some(overlay) = find_node(doc, scope, &|n| role(n).starts_with("omp.overlay.permission"))
	{
		let (text, mut whole, question) = sheet_question(doc, overlay, fallback_msg);
		whole &= shows_only(doc, overlay, &["omp.ask.question", "omp.actions"]);
		let short = short_question(AskKind::Permission.as_str(), &text);
		// Trailing first: the default answer leads, the rarest drop past the cap.
		let buttons: Vec<&Node> = action_buttons(doc, overlay).collect();
		whole &= buttons.len() <= cap;
		let mut labels = Vec::new();
		let mut sent = Vec::new();
		let mut options = Vec::new();
		for button in buttons.iter().rev().take(cap) {
			let said = node_text(doc, button);
			let label = summarize_question(&said, 28);
			let click = click_event(doc, button);
			whole &= !label.is_empty()
				&& click.is_some()
				&& button_label(doc, button).as_ref() == Some(&label);
			if let Some(click) = click
				&& !label.is_empty()
			{
				labels.push(label);
				sent.push(said);
				options.push(click);
			}
		}
		let action = if options.is_empty() {
			PromptAction::DisplayOnly
		} else {
			PromptAction::PermissionOverlay {
				surface: sf.to_owned(),
				options,
				allow: buttons
					.iter()
					.find(|b| b.props().get("tone").and_then(Value::as_str) == Some("accent"))
					.and_then(|b| click_event(doc, b)),
				deny: find_action_button(doc, overlay, &["deny"]).and_then(|b| click_event(doc, b)),
			}
		};
		return Some(Prompt {
			kind: AskKind::Permission,
			text,
			short,
			detail: None,
			options: labels,
			scopes: false,
			whole,
			request: Request { question: vec![question], options: sent, ..Request::default() },
			action,
		});
	}

	// Ask overlay (`omp.overlay.ask`).
	if let Some(overlay) = find_node(doc, scope, &|n| role(n).starts_with("omp.overlay.ask")) {
		let (text, mut whole, question) = sheet_question(doc, overlay, fallback_msg);
		let short = short_question(AskKind::Question.as_str(), &text);
		// Only expose direct single-tap buttons when the sheet is a single radio
		// option list (no typed inputs, no multi-select checkboxes, only 1 list).
		let has_input = find_node(doc, overlay, &|n| role(n) == "omp.ask.input").is_some();
		let has_check = find_node(doc, overlay, &|n| role(n) == "omp.ask.check").is_some();
		let list_count = count_nodes(doc, overlay, &|n| role(n) == "omp.ask.options");
		let submit = find_action_button(doc, overlay, &["submit", "choose", "confirm"]);
		let cancel = find_action_button(doc, overlay, &["cancel", "decline", "skip"]);
		// Choosing an answer presses its submit button; no other shows there.
		whole &= shows_only(doc, overlay, &["omp.ask.question", "omp.ask.options", "omp.actions"])
			&& offers_only(doc, overlay, &[submit]);
		let list = if !has_input && !has_check && list_count == 1 {
			extract_option_list(doc, overlay, cap)
		} else {
			OptionList::default()
		};
		let submit = submit.and_then(|b| click_event(doc, b));
		let action = match (list.id, submit) {
			(Some(list_id), Some(submit)) if !list.ids.is_empty() => PromptAction::AskOverlay {
				surface: sf.to_owned(),
				list_id,
				option_ids: list.ids,
				submit,
				cancel: cancel.and_then(|b| click_event(doc, b)),
			},
			_ => PromptAction::DisplayOnly,
		};
		return Some(Prompt {
			kind: AskKind::Question,
			text,
			short,
			detail: list.detail,
			whole: whole && list.whole,
			request: Request {
				question: vec![question],
				detail: list.sent_detail,
				options: list.sent,
				..Request::default()
			},
			options: list.labels,
			scopes: false,
			action,
		});
	}

	// Plan review overlay (`omp.overlay.planReview`).
	if let Some(overlay) = find_node(doc, scope, &|n| role(n).starts_with("omp.overlay.planReview"))
	{
		let fallback = if fallback_msg.is_empty() {
			"Approve plan?"
		} else {
			fallback_msg
		};
		let (text, mut whole, question) = sheet_question(doc, overlay, fallback);
		let approve = find_action_button(doc, overlay, &["approve", "submit", "accept"]);
		let deny = find_action_button(doc, overlay, &["deny", "reject", "cancel"]);
		// Deny answers there, which a Cancel in its place is not.
		let denies = find_action_button(doc, overlay, &["deny", "reject"]);
		whole &= shows_only(doc, overlay, &["omp.ask.question", "omp.actions"])
			&& offers_only(doc, overlay, &[approve, denies]);
		let approve = approve.and_then(|b| click_event(doc, b));
		let deny = deny.and_then(|b| click_event(doc, b));
		let action = if approve.is_some() || deny.is_some() {
			PromptAction::PlanReview { surface: sf.to_owned(), approve, deny }
		} else {
			PromptAction::DisplayOnly
		};
		return Some(Prompt {
			kind: AskKind::Plan,
			text,
			short: String::from("Plan?"),
			detail: None,
			options: Vec::new(),
			scopes: false,
			whole,
			request: Request { question: vec![question], ..Request::default() },
			action,
		});
	}

	None
}

fn find_questions_prompt(doc: &Document, scope: &Node, sf: &str, cap: usize) -> Option<Prompt> {
	let node = find_node(doc, scope, &|n| n.kind() == Kind::Questions)?;
	let props = node.props();
	let items = props.get("items")?.as_array()?;
	if items.is_empty() {
		return None;
	}
	let step = Props(props).count("step").unwrap_or(0).min(items.len() - 1);
	let item = &items[step];
	let item_id = item.get("id").and_then(Value::as_str)?.to_owned();
	let prompt_raw = item.get("prompt").and_then(Value::as_str).unwrap_or("");
	let text = summarize_question(prompt_raw, 96);
	// The list draws every question at once, the others one at a time. One that
	// is not required has Skip beside its choices, a later one Back.
	let mut whole = text == prompt_raw.trim()
		&& step == 0
		&& item.get("required") == Some(&Value::Bool(true))
		&& says_only(props, &["items", "step", "answers", "variant", "submit"])
		&& items
			.iter()
			.all(|item| item.get("id").is_some_and(Value::is_string))
		&& (items.len() == 1 || props.get("variant").and_then(Value::as_str) != Some("list"))
		&& item.as_object().is_some_and(|item| {
			says_only(item, &["id", "prompt", "description", "choices", "multi", "other", "required"])
		});
	let short = short_question(AskKind::Question.as_str(), &text);
	let description = item
		.get("description")
		.and_then(Value::as_str)
		.unwrap_or("");
	let detail = Some(summarize_question(description, 72)).filter(|d| !d.is_empty());
	whole &= detail.as_deref().unwrap_or("") == description.trim();
	let multi = item.get("multi").and_then(Value::as_bool).unwrap_or(false);
	let inline = props.get("variant").and_then(Value::as_str) == Some("inline");
	let mut labels = Vec::new();
	let mut sent = Vec::new();
	let mut values = Vec::new();
	if !multi && let Some(choices) = item.get("choices").and_then(Value::as_array) {
		// Its own answer (`other`) is one more, typed in Tern.
		whole &= choices.len() <= cap
			&& item
				.get("other")
				.is_none_or(|other| matches!(other, Value::Null | Value::Bool(false)));
		for c in choices.iter().take(cap) {
			if let (Some(val), Some(lbl)) =
				(c.get("value").and_then(Value::as_str), c.get("label").and_then(Value::as_str))
			{
				let label = summarize_question(lbl, 28);
				// A blank value is no answer in Tern: Next and Submit stay off.
				whole &= label == lbl.trim()
					&& (inline || !val.trim().is_empty())
					&& c
						.as_object()
						.is_some_and(|c| says_only(c, &["value", "label"]));
				labels.push(label);
				sent.push(lbl.to_owned());
				values.push(val.to_owned());
			} else {
				whole = false;
			}
		}
	}
	let answers = props
		.get("answers")
		.and_then(Value::as_object)
		.cloned()
		.unwrap_or_default();
	let is_last = step + 1 >= items.len();
	// The last answer submits, under the program's own label if it has one.
	whole &= !is_last || is_blank(props.get("submit"));
	let action = if !values.is_empty() {
		PromptAction::Questions {
			surface: sf.to_owned(),
			node_id: node.id().to_owned(),
			item_id,
			choice_values: values,
			answers,
			is_last,
			inline,
		}
	} else {
		PromptAction::DisplayOnly
	};
	Some(Prompt {
		kind: AskKind::Question,
		text,
		short,
		detail,
		whole,
		request: Request {
			question: vec![prompt_raw.to_owned()],
			detail: Some(description.to_owned()),
			options: sent,
			..Request::default()
		},
		options: labels,
		scopes: false,
		action,
	})
}

/// Props that place, colour or wire a node and say nothing of their own.
const SILENT: &[&str] = &[
	"active",
	"align",
	"anchor",
	"basis",
	"chatPart",
	"composerPart",
	"cursor",
	"gap",
	"grow",
	"justify",
	"key",
	"max",
	"measure",
	"min",
	"modal",
	"motionKey",
	"pick",
	"role",
	"selected",
	"side",
	"size",
	"tone",
	"transition",
	"transitionMs",
	"virtual",
	"wrap",
];

/// The props that hold a node's own text; one alone says what it draws.
const TEXT: &[&str] = &["text", "md", "spans", "label"];

/// Whether `props` say nothing beside those in `read` and the [`SILENT`] ones.
///
/// Any other prop that is not empty counts as something drawn, also one Tern
/// does not know: what is asked then shows whole only in Tern. So do `actions`
/// other than a press outside, which may answer in a way of their own.
fn says_only(props: &Map<String, Value>, read: &[&str]) -> bool {
	props.iter().all(|(key, value)| {
		read.contains(&key.as_str())
			|| SILENT.contains(&key.as_str())
			|| *value == Value::Bool(false)
			|| is_blank(Some(value))
			|| key == "actions" && acts_only(value, &["outside"])
	})
}

/// Whether the `actions` prop `actions` does nothing on any gesture but those
/// in `on`: it has no menu, for one.
fn acts_only(actions: &Value, on: &[&str]) -> bool {
	let idle = |act: &Value| act.is_null() || act.as_array().is_some_and(Vec::is_empty);
	actions.as_object().is_some_and(|actions| {
		actions
			.iter()
			.all(|(gesture, act)| on.contains(&gesture.as_str()) || idle(act))
	})
}

/// Whether a text prop's `value` reads and says nothing.
fn is_blank(value: Option<&Value>) -> bool {
	read_text(value).is_some_and(|text| text.trim().is_empty())
}

/// The one of the [`TEXT`] props that `node`'s kind draws, if any.
fn drawn_text(node: &Node) -> Option<&'static str> {
	match node.kind() {
		Kind::Item => Some("label"),
		Kind::Text if node.prop("spans").is_some_and(Value::is_array) => Some("spans"),
		Kind::Text | Kind::Md | Kind::Button => Some("text"),
		_ => None,
	}
}

/// Whether the [`TEXT`] props of `node` that its kind does not draw are blank.
fn says_no_undrawn(node: &Node) -> bool {
	let drawn = drawn_text(node);
	TEXT
		.iter()
		.all(|&key| Some(key) == drawn || is_blank(node.prop(key)))
}

/// All that `node` draws, when that is one text of its own; `None` when it
/// says anything else, `read` aside.
fn only_text(doc: &Document, node: &Node, read: &[&str]) -> Option<String> {
	let props = node.props();
	let drawn = drawn_text(node)?;
	let value = props.get(drawn);
	if drawn == "text" && value.is_some_and(Value::is_array) {
		return None;
	}
	let text = read_text(value)?;
	(says_no_undrawn(node)
		&& says_only(props, &[TEXT, read].concat())
		&& doc.children(node).next().is_none())
	.then(|| text.trim().to_owned())
}

/// Whether Markdown draws the line `text` as it is written: it has no
/// character that may mark something up, but for those inside words.
fn reads_as_written(text: &str) -> bool {
	let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
	let number = text.trim_start_matches(|c: char| c.is_ascii_digit());
	word(text.chars().next())
		&& (number.len() == text.len() || !number.starts_with(['.', ')']))
		&& !text.to_ascii_lowercase().contains("www.")
		&& text.char_indices().all(|(at, c)| match c {
			'_' => word(text[..at].chars().next_back()) && word(text[at + 1..].chars().next()),
			':' => text[at + 1..].starts_with(' '),
			' ' | '.' | ',' | ';' | '?' | '!' | '\'' | '"' | '(' | ')' | '-' | '/' | '%' => true,
			_ => c.is_ascii_alphanumeric() || !c.is_ascii(),
		})
}

/// All that action button `button` says beside its one keycap; `None` when that
/// is more than one label, or it does more than a click.
fn button_label(doc: &Document, button: &Node) -> Option<String> {
	if let Some(actions) = button.prop("actions")
		&& !is_blank(Some(actions))
		&& !acts_only(actions, &["click", "outside"])
	{
		return None;
	}
	let mut label = String::new();
	let mut keys: Vec<&str> = Vec::new();
	if button.kind() == Kind::Button {
		label = only_text(doc, button, &["title", "actions"])?;
	} else {
		if button.kind() != Kind::Row || !says_only(button.props(), &["title", "actions"]) {
			return None;
		}
		for child in doc.children(button) {
			match child.kind() {
				Kind::Text if label.is_empty() => label = only_text(doc, child, &[])?,
				Kind::Kbd if says_only(child.props(), &[]) => {},
				// A name that is no key's is drawn as written.
				Kind::Kbd if keys.is_empty() && says_only(child.props(), &["keys"]) => {
					keys = child
						.prop("keys")?
						.as_array()?
						.iter()
						.map(Value::as_str)
						.collect::<Option<Vec<_>>>()
						.filter(|keys| stencil_kit::names_chord(keys))?;
				},
				_ => return None,
			}
		}
	}
	// Its tooltip repeats the label, and the key after it.
	let title = read_text(button.prop("title"))?;
	let more = title.trim();
	let more = more.strip_prefix(label.as_str()).unwrap_or(more).trim();
	(more.is_empty() || keys.contains(&more)).then_some(label)
}

/// Whether the action row of `overlay` has each of the buttons `answers` and no
/// other, and each can be pressed from outside and says no more than what it
/// does.
fn offers_only(doc: &Document, overlay: &Node, answers: &[Option<&Node>]) -> bool {
	answers.iter().all(|answer| answer.is_some())
		&& action_buttons(doc, overlay).all(|button| {
			says_its_key(doc, button)
				&& click_event(doc, button).is_some()
				&& answers
					.iter()
					.any(|answer| answer.is_some_and(|answer| answer.id() == button.id()))
		})
}

/// Whether action button `button` says no more than what it does.
fn says_its_key(doc: &Document, button: &Node) -> bool {
	button_label(doc, button)
		.is_some_and(|label| label.is_empty() || label.eq_ignore_ascii_case(button_key(button)))
}

/// Whether all the sheet `node` draws is one question and at most one of each
/// other of `parts` (roles), whose options and buttons the caller reads itself.
fn shows_only(doc: &Document, node: &Node, parts: &[&str]) -> bool {
	fn walk<'a>(doc: &'a Document, node: &'a Node, parts: &[&str], seen: &mut Vec<&'a str>) -> bool {
		let part = role(node);
		if !parts.contains(&part) {
			return match node.kind() {
				Kind::Col | Kind::Row | Kind::Overlay | Kind::Spacer => {
					says_only(node.props(), &[])
						&& doc
							.children(node)
							.all(|child| walk(doc, child, parts, seen))
				},
				_ => false,
			};
		}
		if seen.contains(&part) {
			return false;
		}
		seen.push(part);
		match part {
			"omp.ask.question" => {
				matches!(node.kind(), Kind::Md | Kind::Text)
					&& only_text(doc, node, &[]).is_some_and(|text| {
						!text.is_empty() && (node.kind() == Kind::Text || reads_as_written(&text))
					})
			},
			"omp.ask.options" => node.kind() == Kind::List && says_only(node.props(), &[]),
			_ => {
				node.kind() == Kind::Row
					&& says_only(node.props(), &[])
					&& doc.children(node).all(|child| {
						role(child) == "omp.btn"
							|| child.kind() == Kind::Spacer && says_only(child.props(), &[])
					})
			},
		}
	}
	let mut seen = Vec::new();
	walk(doc, node, parts, &mut seen) && seen.contains(&"omp.ask.question")
}

/// An ask sheet's radio list, up to a cap of options.
#[derive(Default)]
struct OptionList {
	/// Its node's id.
	id:          Option<String>,
	/// The options' labels.
	labels:      Vec<String>,
	/// The options' row ids.
	ids:         Vec<String>,
	/// The first detail among them.
	detail:      Option<String>,
	/// The options' texts and that detail, as they were sent.
	sent:        Vec<String>,
	sent_detail: Option<String>,
	/// Whether the labels say all its rows do.
	whole:       bool,
}

/// `overlay`'s radio list, up to `cap` options, the free-text row left out.
fn extract_option_list(doc: &Document, overlay: &Node, cap: usize) -> OptionList {
	let Some(list) = find_node(doc, overlay, &|n| role(n) == "omp.ask.options") else {
		return OptionList::default();
	};
	let mut out =
		OptionList { id: Some(list.id().to_owned()), whole: true, ..OptionList::default() };
	for child in doc.children(list) {
		let said = node_text(doc, child);
		let label = summarize_question(&said, 28);
		if role(child) != "omp.ask.option"
			|| list::takes_typing(child)
			|| label.is_empty()
			|| out.labels.len() >= cap
		{
			out.whole = false;
			continue;
		}
		// The one detail shown does not say whose it is, nor a label that its row
		// has a menu, as one that takes a note does.
		out.whole &=
			child.kind() == Kind::Item && only_text(doc, child, &[]).as_ref() == Some(&label);
		if out.detail.is_none() {
			out.sent_detail = child
				.prop("detail")
				.map(|detail| text::plain(&Span::parse(detail.get("t").unwrap_or(detail))));
			out.detail = out
				.sent_detail
				.as_ref()
				.map(|detail| summarize_question(detail, 64))
				.filter(|detail| !detail.is_empty());
		}
		out.labels.push(label);
		out.sent.push(said);
		out.ids.push(child.id().to_owned());
	}
	out
}

/// The buttons (`omp.btn`) of `overlay`'s action row, left to right.
fn action_buttons<'a>(doc: &'a Document, overlay: &'a Node) -> impl Iterator<Item = &'a Node> {
	find_node(doc, overlay, &|n| role(n) == "omp.actions")
		.into_iter()
		.flat_map(|actions| doc.children(actions))
		.filter(|b| role(b) == "omp.btn")
}

/// The key of action button `button`, the last part of its id.
fn button_key(button: &Node) -> &str {
	button.id().rsplit('.').next().unwrap_or_default()
}

/// The first of `overlay`'s action buttons keyed one of `keys`.
fn find_action_button<'a>(doc: &'a Document, overlay: &'a Node, keys: &[&str]) -> Option<&'a Node> {
	action_buttons(doc, overlay).find(|b| keys.iter().any(|k| button_key(b).eq_ignore_ascii_case(k)))
}

fn count_nodes(doc: &Document, node: &Node, test: &impl Fn(&Node) -> bool) -> usize {
	let own = usize::from(test(node));
	own + doc
		.children(node)
		.map(|c| count_nodes(doc, c, test))
		.sum::<usize>()
}

#[cfg(test)]
mod tests {
	use xutf::{GeneralCategory, general_category};

	use super::*;

	#[test]
	fn a_status_maps_to_one_state_and_only_calling_states_alert() {
		let cases = [
			(None, AttentionState::Idle, None),
			(Some(State::Idle), AttentionState::Idle, None),
			(Some(State::Working), AttentionState::Working, None),
			(Some(State::Blocked), AttentionState::Waiting, Some(Alert::Waiting)),
			(Some(State::Done), AttentionState::Finished, Some(Alert::Finished)),
			(Some(State::Error), AttentionState::Failed, Some(Alert::Failed)),
		];
		for (status, state, alert) in cases {
			assert_eq!(AttentionState::of(status), state, "{status:?}");
			assert_eq!(state.alert(), alert, "{state:?}");
		}
	}

	#[test]
	fn a_notice_waits_only_while_its_program_reports_no_status() {
		let mut screen = Screen::new(20, 4);
		assert_eq!(AttentionState::of_notice(&screen), Some(AttentionState::Waiting));
		screen.feed(b"\x1b]7501;state=working\x1b\\");
		assert_eq!(AttentionState::of_notice(&screen), None);
	}

	/// The notification the OSC `bytes` asks a terminal for.
	fn noticed(bytes: &[u8]) -> Notification {
		let mut screen = Screen::new(20, 4);
		screen.feed(bytes);
		screen
			.take_events()
			.into_iter()
			.find_map(|event| match event {
				stencil_term::Event::Notification(notification) => Some(notification),
				_ => None,
			})
			.expect("a notification")
	}

	#[test]
	fn a_notice_reads_as_its_title_alone_or_over_its_body() {
		let (text, sub) = notice_text(noticed(b"\x1b]9;Build done\x07"));
		assert_eq!((text.as_str(), sub.as_str()), ("Build done", ""));
		assert_eq!(notice_line(&text, &sub), "Build done");
		let (text, sub) = notice_text(noticed(b"\x1b]777;notify;omp;Allow edit?\x07"));
		assert_eq!((text.as_str(), sub.as_str()), ("omp", "Allow edit?"));
		assert_eq!(notice_line(&text, &sub), "omp: Allow edit?");
	}

	#[test]
	fn an_answer_is_its_buttons_action_and_nothing_else_answers() {
		for answer in [
			Answer::Once,
			Answer::Session,
			Answer::Deny,
			Answer::Option(0),
			Answer::Option(1),
			Answer::Option(2),
			Answer::Option(3),
		] {
			assert_eq!(Answer::of(answer.as_str()), Some(answer));
		}
		for other in ["open", "allow", "Deny", "allow-always", "opt:4", "opt:", ""] {
			assert_eq!(Answer::of(other), None, "{other}");
		}
	}

	#[test]
	fn an_answer_sends_what_the_approvals_own_buttons_send() {
		let make = |scopes| Prompt {
			kind: AskKind::Permission,
			text: String::from("Allow?"),
			short: String::from("Allow?"),
			detail: None,
			options: Vec::new(),
			scopes,
			whole: true,
			request: Request::default(),
			action: PromptAction::ToolApproval {
				surface: String::from("s:1"),
				node: String::from("n"),
				scopes,
			},
		};
		let scoped = make(true);
		let said = |act: &str, value: Option<&str>| {
			let mut ev = json!({ "ev": "action", "sf": "s:1", "id": "n", "act": act });
			if let Some(value) = value {
				ev["value"] = json!(value);
			}
			vec![ev]
		};
		assert_eq!(scoped.events(Answer::Once), said("allow", Some("once")));
		assert_eq!(scoped.events(Answer::Session), said("allow", Some("session")));
		assert_eq!(scoped.events(Answer::Deny), said("deny", Some("once")));
		assert!(scoped.events(Answer::Option(0)).is_empty());
		// One that offers no scopes takes no scope: either allow is its one.
		let plain = make(false);
		assert_eq!(plain.events(Answer::Once), said("allow", None));
		assert_eq!(plain.events(Answer::Session), said("allow", None));
		assert_eq!(plain.events(Answer::Deny), said("deny", None));
	}

	#[test]
	fn a_command_that_hides_characters_shows_them_and_allows_the_same() {
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		for (verb, body) in [
			("o", json!({"id": "s1", "mode": "inline", "role": "omp.session"})),
			(
				"f",
				json!({"sf": "s1", "s": 1, "ops": [["add", "main", "s1", null, {
					"id": "main", "k": "col", "c": [{"id": "t", "k": "tool", "p": {
						"title": "Bash", "status": "ask", "target": "echo \u{202e}txt.sh\u{202c}"
					}}]
				}]]}),
			),
		] {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		let p = prompt(&screen, "").expect("an approval");
		assert_eq!(p.text, "Bash echo <U+202E>txt.sh<U+202C>?");
		assert_eq!(p.events(Answer::Once), [
			json!({"ev": "action", "sf": "s1", "id": "t", "act": "allow"})
		]);
	}

	#[test]
	fn extracts_single_choice_ask_overlay_and_builds_select_plus_submit_events() {
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		let send = |screen: &mut Screen, verb: &str, body: Value| {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		};
		send(&mut screen, "o", json!({"id": "s1", "mode": "inline", "role": "omp.session"}));
		send(
			&mut screen,
			"f",
			json!({
				"sf": "s1",
				"s": 1,
				"ops": [[
					"add", "layer", "s1", null,
					{"id": "layer", "k": "col", "c": [
						{"id": "ask", "k": "overlay", "p": {"role": "omp.overlay.ask"}, "c": [
							{"id": "ask.q", "k": "md", "p": {"role": "omp.ask.question", "md": "**Which database** should sessions use?"}},
							{"id": "ask.opts", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
								{"id": "ask.opts.0", "k": "item", "p": {"role": "omp.ask.option", "spans": [{"t": "SQLite"}], "detail": {"t": "One file, no new service"}}},
								{"id": "ask.opts.1", "k": "item", "p": {"role": "omp.ask.option", "spans": [{"t": "Postgres"}]}}
							]},
							{"id": "ask.actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
								{"id": "ask.actions.cancel", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}},
								{"id": "ask.actions.submit", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}}
							]}
						]}
					]}
				]]
			}),
		);
		let p = prompt(&screen, "").expect("ask prompt");
		assert_eq!(p.kind, AskKind::Question);
		assert_eq!(p.text, "Which database should sessions use?");
		assert_eq!(p.short, "Which DB?");
		assert_eq!(p.detail.as_deref(), Some("One file, no new service"));
		assert_eq!(p.options, ["SQLite", "Postgres"]);
		assert!(p.answerable());
		assert_eq!(p.events(Answer::Option(1)), vec![
			json!({"ev": "select", "sf": "s1", "id": "ask.opts", "item": "ask.opts.1"}),
			json!({"ev": "action", "sf": "s1", "id": "ask.actions.submit", "act": "click"}),
		]);
	}

	#[test]
	fn a_permission_sheet_docked_over_the_composer_answers_with_its_buttons_the_default_first() {
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		let send = |screen: &mut Screen, verb: &str, body: Value| {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		};
		let button = |key: &str, label: &str, tone: Option<&str>| {
			let id = format!("perm.actions.{key}");
			json!({"id": id, "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}, "tone": tone}, "c": [
				{"id": format!("{id}.label"), "k": "text", "p": {"text": label}}
			]})
		};
		send(&mut screen, "o", json!({"id": "s1", "mode": "inline", "role": "omp.session"}));
		send(
			&mut screen,
			"f",
			json!({
				"sf": "s1",
				"s": 1,
				"ops": [[
					"add", "dock", "s1", null,
					{"id": "dock", "k": "col", "c": [
						{"id": "dock.composer", "k": "col", "c": [
							{"id": "dock.composer.dialog", "k": "col", "p": {"role": "omp.dock.dialog"}, "c": [
								{"id": "perm", "k": "col", "p": {"role": "omp.overlay.permission"}, "c": [
									{"id": "perm.q", "k": "md", "p": {"role": "omp.ask.question", "md": "Run `ls`"}},
									{"id": "perm.actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
										button("1", "Never", None),
										button("deny", "Deny", None),
										button("2", "Always allow", None),
										button("0", "Allow", Some("accent")),
									]}
								]}
							]},
							{"id": "dock.composer.editor", "k": "col", "p": {"role": "omp.editor", "folded": true}}
						]}
					]}
				]]
			}),
		);
		let p = prompt(&screen, "").expect("permission prompt");
		assert_eq!(p.kind, AskKind::Permission);
		assert_eq!(
			p.options,
			["Allow", "Always allow", "Deny"],
			"trailing first, Never past the cap"
		);
		let click = |id: &str| vec![json!({"ev": "action", "sf": "s1", "id": id, "act": "click"})];
		assert_eq!(p.events(Answer::Option(0)), click("perm.actions.0"));
		assert_eq!(p.events(Answer::Option(2)), click("perm.actions.deny"));
		assert!(p.events(Answer::Option(3)).is_empty());
		assert_eq!(p.events(Answer::Once), click("perm.actions.0"));
		assert_eq!(p.events(Answer::Session), click("perm.actions.0"));
		assert_eq!(p.events(Answer::Deny), click("perm.actions.deny"));
	}
	/// The prompt of a tool that waits for approval with `props`, over a program
	/// whose status says `message`. It offers no Always unless `props` do.
	fn approval(mut props: Value, message: &str) -> Prompt {
		let ask = &mut props["ask"];
		if ask.get("always").is_none() {
			ask["always"] = json!(false);
		}
		approval_as_sent(&props, message)
	}

	/// [`approval`] with `props` alone.
	fn approval_as_sent(props: &Value, message: &str) -> Prompt {
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		let open = json!({"id": "s1", "mode": "inline"});
		let frame = json!({"sf": "s1", "s": 1, "ops": [
			["add", "t", "s1", null, {"id": "t", "k": "tool", "p": props}]
		]});
		for (verb, body) in [("o", open), ("f", frame)] {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		prompt(&screen, message).expect("an approval")
	}

	#[test]
	fn a_lock_screen_answers_an_approval_only_where_it_shows_all_of_it() {
		let bash = |command: &str| json!({"title": "Bash", "status": "ask", "target": command});
		let short = approval(bash("cargo test"), "Allow a command?");
		assert_eq!(short.text, "Bash cargo test?", "the command, not a message without it");
		assert!(short.answers_on_lock_screen());
		for command in [
			"rm -rf build/*",
			"echo done\nrm -rf /srv/www",
			"echo done? rm -rf /srv/www",
			"tar -czf - build/release | ssh deploy@build-01",
			&"a".repeat(200),
			// Wider than any two digits: three em dashes, a ligature of a whole
			// phrase, a cuneiform sign, an emoji.
			": \u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b} \
			 \u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b}\u{2e3b};rm x",
			"ls \u{2e3a}",
			"ls \u{2e3b}",
			"ls \u{fdfd}",
			"ls \u{12000}",
			"ls \u{1f600}",
		] {
			let asked = approval(bash(command), "");
			assert!(!asked.answers_on_lock_screen(), "{command:?} shows as {:?}", asked.text);
			assert!(asked.answerable(), "Tern still answers it");
		}
		for command in ["cat größe", "cat отчёт", "cat 報告書", "cat تقرير", "cat रिपोर्ट"]
		{
			let asked = approval(bash(command), "");
			assert!(asked.answers_on_lock_screen(), "{command:?} shows as {:?}", asked.text);
		}
		let titled =
			json!({"title": "Edit", "status": "ask", "text": "This replaces the whole file"});
		assert!(!approval(titled, "").answers_on_lock_screen(), "its text does not show");
	}

	#[test]
	fn an_approval_marks_blanks_and_control_characters() {
		for (sent, shown) in [
			("rm a\u{2800}b", "Bash rm a<U+2800>b?"),
			("rm a\u{7}b", "Bash rm a<U+0007>b?"),
			("rm a\u{8}b", "Bash rm a<U+0008>b?"),
		] {
			let asked = approval(json!({"title": "Bash", "status": "ask", "target": sent}), "");
			assert_eq!(asked.text, shown);
		}
	}

	#[test]
	fn joiners_show_in_a_command_and_spell_the_words_around_it() {
		// "Web search", as Tern names the tool in Persian.
		let name = "جست\u{200c}وجو در وب";
		let asked = |kind: &str, target: &str| {
			let props = json!({"title": name, "status": "ask", "target": target, "targetKind": kind});
			approval(props, "").text
		};
		assert_eq!(asked("command", "rm می\u{200c}خ"), format!("{name} rm می<U+200C>خ?"));
		assert_eq!(asked("query", "می\u{200c}خ"), format!("{name} می\u{200c}خ?"));
		assert_eq!(asked("query", "a\u{200c}b"), format!("{name} a<U+200C>b?"));
	}

	#[test]
	fn a_permission_sheets_own_words_read_as_they_are_spelled() {
		// "Allow this tool call?" and "Allow", as Tern and an agent say them in
		// Persian.
		let question = "به این فراخوانی ابزار اجازه می\u{200c}دهید؟";
		let label = "اجازه می\u{200c}دهم";
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		let open = json!({"id": "s1", "mode": "inline"});
		let frame = json!({"sf": "s1", "s": 1, "ops": [["add", "perm", "s1", null, {
			"id": "perm", "k": "col", "p": {"role": "omp.overlay.permission"}, "c": [
				{"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": question}},
				{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": [
					{"id": "acts.0", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}, "tone": "accent"}, "c": [
						{"id": "acts.0.l", "k": "text", "p": {"text": label}}
					]}
				]}
			]
		}]]});
		for (verb, body) in [("o", open), ("f", frame)] {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		let asked = prompt(&screen, "").expect("a permission");
		assert_eq!(asked.text, question);
		assert_eq!(asked.options, [label]);
	}

	#[test]
	fn an_approvals_command_shows_however_its_text_was_sent() {
		for target in [
			json!([{"t": "rm "}, {"t": "-rf www", "s": "path"}]),
			json!(["rm ", "-rf www"]),
			json!("rm -rf www"),
		] {
			for title in [json!("Bash"), json!([{"t": "Bash"}])] {
				let asked = approval(json!({"title": title, "status": "ask", "target": target}), "");
				assert_eq!(asked.text, "Bash rm -rf www?", "{title} {target}");
				assert!(asked.answers_on_lock_screen(), "{title} {target}");
			}
		}
		for unread in [json!({"t": "rm -rf www"}), json!([{"text": "rm -rf www"}]), json!(7)] {
			let asked = approval(json!({"title": "Bash", "status": "ask", "target": unread}), "");
			assert!(!asked.answers_on_lock_screen(), "{unread} shows as {:?}", asked.text);
		}
	}

	#[test]
	fn a_message_stands_for_a_command_only_where_there_is_none() {
		let props = |target: &str| json!({"title": "Bash", "status": "ask", "target": target});
		for (target, message) in
			[("ls", "Bash wants to run tools?"), ("make", "Bash wants to make a change?")]
		{
			assert_eq!(approval(props(target), message).text, format!("Bash {target}?"));
		}
		let titled = || json!({"title": "Edit", "status": "ask"});
		let edit = approval(titled(), "Edit the readme?");
		assert_eq!(edit.text, "Edit the readme?");
		assert!(!edit.answers_on_lock_screen(), "the approval itself does not say so");
		let edit = approval(titled(), "Show Editor?");
		assert_eq!(edit.text, "Edit?");
		assert!(edit.answers_on_lock_screen());
		let blank = approval(json!({"status": "ask"}), "Run the tests?");
		assert!(!blank.answers_on_lock_screen(), "nor one that says nothing");
		let own = json!({"text": "ls", "status": "ask"});
		assert_eq!(approval(own, "Run tools?").text, "ls");
	}

	#[test]
	fn a_lock_screen_leaves_an_approval_that_says_more_than_it_shows_to_tern() {
		let asked = |more: &Value| {
			let mut props = json!({"title": "Bash", "status": "ask", "target": "cargo test"});
			for (key, value) in more.as_object().expect("an object") {
				props[key] = value.clone();
			}
			approval(props, "")
		};
		for same in [
			json!({"ask": {"allow": "Allow", "deny": "Deny", "scopes": []}}),
			json!({"confirm": "strip"}),
			json!({"confirm": "scopes", "ask": {"scopes": [{"id": "once"}, {"id": "session"}]}}),
			json!({"confirm": "scopes", "ask": {"scopes": [
				{"id": "once", "label": "Only this time"},
				{"id": "session", "label": "For this session"}
			]}}),
			json!({"note": "", "badges": [], "meta": []}),
			json!({"meta": ["+8 −1"]}),
			json!({"command": "cargo test"}),
			json!({"actions": {"menu": [], "hold": null, "outside": "fold"}}),
		] {
			assert!(asked(&same).answers_on_lock_screen(), "{same}");
		}
		assert_eq!(asked(&json!({"meta": ["+8 -1"]})).detail.as_deref(), Some("+8 −1"));
		for more in [
			json!({"ask": {"allow": "Allow, and don't ask again for cargo"}}),
			json!({"ask": {"deny": "Deny and stop"}}),
			json!({"ask": {"text": "Let it run as root?"}}),
			json!({"confirm": "scopes", "ask": {"scopes": [{"id": "session", "label": "For good"}]}}),
			json!({"note": "as root"}),
			json!({"note": [{"t": "as root"}]}),
			json!({"badges": [{"text": "prod", "tone": "warning"}]}),
			json!({"meta": ["in /srv/www"]}),
			json!({"meta": [[{"t": "in /srv/www"}]]}),
			json!({"meta": ["+8 −1", "in /srv/www"]}),
			json!({"meta": ["+8 −1", "+900 −900"]}),
			json!({"command": "cargo test && rm -rf /srv/www"}),
			json!({"actions": {"menu": [{"id": "always", "label": "Always allow"}]}}),
			json!({"actions": {"hold": ["always"]}}),
			json!({"actions": {"swipe": {"up": "always"}}}),
			json!({"actions": {"click": "always"}}),
		] {
			assert!(!asked(&more).answers_on_lock_screen(), "{more}");
			assert!(asked(&more).answerable(), "Tern still answers it");
		}
	}

	#[test]
	fn a_lock_screen_answers_no_approval_that_also_offers_always() {
		let tool = |more: Value| {
			let mut props = json!({"title": "Bash", "status": "ask", "target": "cargo test"});
			for (key, value) in more.as_object().expect("an object") {
				props[key] = value.clone();
			}
			approval_as_sent(&props, "")
		};
		let hidden = json!({"ask": {"always": false}});
		assert!(tool(hidden).answers_on_lock_screen(), "Deny and Allow alone");
		assert!(tool(json!({"confirm": "strip"})).answers_on_lock_screen(), "a strip has no Always");
		let both = [json!({"id": "once"}), json!({"id": "session"})];
		let all = json!([both[0], both[1], {"id": "always", "label": "Always"}]);
		// Its own Allow would send the scope the program picked.
		let picked = json!({"confirm": "scopes", "ask": {"scope": "session", "scopes": both}});
		assert!(!tool(picked).answers_on_lock_screen());
		for more in [
			json!({}),
			json!({"confirm": "card"}),
			json!({"ask": {}}),
			json!({"ask": {"always": null}}),
			json!({"ask": {"always": ""}}),
			json!({"ask": {"always": "Always"}}),
			json!({"confirm": "scopes"}),
			json!({"confirm": "scopes", "ask": {"always": false}}),
			json!({"confirm": "scopes", "ask": {"scopes": all}}),
			json!({"confirm": "scopes", "ask": {"scopes": [both[0]]}}),
			json!({"confirm": "scopes", "ask": {"scopes": [
				both[0], {"id": "session", "label": "Always, in this repo"}
			]}}),
		] {
			assert!(!tool(more.clone()).answers_on_lock_screen(), "{more}");
			assert!(tool(more).answerable(), "Tern still answers it");
		}
	}

	#[test]
	fn a_lock_screen_leaves_a_plan_whose_buttons_say_more_to_tern() {
		let sheet = |buttons: &[(&str, &str)], head: Value| {
			let button = |id: &str, label: &str| {
				json!({"id": id, "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
					{"id": format!("{id}.l"), "k": "text", "p": {"text": label}}
				]})
			};
			let plan = json!({"id": "plan", "k": "overlay",
			"p": {"role": "omp.overlay.planReview", "head": head}, "c": [
				{"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": "Approve the plan?"}},
				{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": buttons
					.iter()
					.map(|(key, label)| button(&format!("acts.{key}"), label))
					.collect::<Vec<_>>()}
			]});
			let mut screen = Screen::with_config(80, 24, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			let open = json!({"id": "s1", "mode": "inline"});
			let frame = json!({"sf": "s1", "s": 1, "ops": [["add", "plan", "s1", null, plan]]});
			for (verb, body) in [("o", open), ("f", frame)] {
				screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
			}
			prompt(&screen, "")
				.expect("a plan")
				.answers_on_lock_screen()
		};
		let (deny, allow) = (("deny", "Deny"), ("approve", "Approve"));
		let asked = |approve: &str, head: Value| sheet(&[deny, ("approve", approve)], head);
		assert!(asked("Approve", Value::Null));
		for more in [("refine", "Refine"), ("cancel", "Cancel"), ("later", "")] {
			assert!(!sheet(&[deny, more, allow], Value::Null), "{more:?} does not show there");
		}
		assert!(!sheet(&[allow], Value::Null), "Deny would do nothing");
		assert!(sheet(&[("reject", "Reject"), allow], Value::Null));
		assert!(!sheet(&[("cancel", "Cancel"), allow], Value::Null), "Cancel is no Deny");
		assert!(!asked("Approve and run every edit", Value::Null), "the button");
		assert!(!asked("Approve", json!("Deletes the staging host")), "the sheet's title");
	}

	#[test]
	fn a_lock_screen_leaves_a_permission_with_more_than_its_question_to_tern() {
		let ask = |body: Value, allow: &str| {
			let mut screen = Screen::with_config(80, 24, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			let button = |id: &str, label: &str| {
				json!({"id": id, "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
					{"id": format!("{id}.l"), "k": "text", "p": {"text": label}}
				]})
			};
			let open = json!({"id": "s1", "mode": "inline"});
			let frame = json!({"sf": "s1", "s": 1, "ops": [["add", "perm", "s1", null, {
				"id": "perm", "k": "col", "p": {"role": "omp.overlay.permission"}, "c": [
					{"id": "body", "k": "col", "c": body},
					{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": [
						button("deny", "Deny"), button("0", allow)
					]}
				]
			}]]});
			for (verb, body) in [("o", open), ("f", frame)] {
				screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
			}
			prompt(&screen, "")
				.expect("a permission")
				.answers_on_lock_screen()
		};
		let question =
			json!({"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": "Run a command?"}});
		let command = json!({"id": "c", "k": "code", "p": {"text": "rm -rf /srv/www"}});
		assert!(ask(json!([question]), "Allow"));
		assert!(!ask(json!([question, command]), "Allow"), "the command does not show");
		assert!(!ask(json!([question]), "Allow commands that start with rm -rf"), "a label is cut");
	}
	/// A screen whose live surface's root holds `node`.
	fn screen_with(node: &Value) -> Screen {
		let mut screen = Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		let open = json!({"id": "s1", "mode": "inline"});
		let frame = json!({"sf": "s1", "s": 1, "ops": [["add", node["id"], "s1", null, node]]});
		for (verb, body) in [("o", open), ("f", frame)] {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		screen
	}

	/// The prompt of the live surface whose root holds `node`, over a program
	/// whose status says `message`.
	fn prompted(node: &Value, message: &str) -> Prompt {
		prompt(&screen_with(node), message).expect("a question")
	}

	/// Whether a Lock Screen answers the live surface whose root holds `node`.
	fn on_lock_screen(node: &Value) -> bool {
		let asked = prompted(node, "");
		assert_eq!(asked.kind, AskKind::Question);
		assert!(asked.answerable(), "Tern answers it either way");
		asked.answers_on_lock_screen()
	}

	#[test]
	fn a_status_message_never_stands_in_for_a_sheets_question() {
		let button = |key: &str, label: &str| {
			json!({"id": format!("acts.{key}"), "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
				{"id": format!("{key}.l"), "k": "text", "p": {"text": label}}
			]})
		};
		let options = json!({"id": "opts", "k": "list", "p": {"role": "omp.ask.options"},
			"c": [row("0", "Yes", json!({})), row("1", "No", json!({}))]});
		let decide = [button("deny", "Deny"), button("approve", "Approve")];
		for (overlay, options, buttons) in [
			("omp.overlay.permission", None, &decide[..]),
			("omp.overlay.planReview", None, &decide[..]),
			("omp.overlay.ask", Some(options), &[button("submit", "Submit")][..]),
		] {
			let asked = |question: Value| {
				let mut parts = vec![json!({"id": "q", "k": "text", "p": question})];
				parts.extend(options.clone());
				parts.push(json!({"id": "acts", "k": "row", "p": {"role": "omp.actions"},
					"c": buttons}));
				let sheet = json!({"id": "s", "k": "col", "p": {"role": overlay}, "c": parts});
				prompted(&sheet, "Run the tests?")
			};
			let spans = json!([{"t": "Delete prod?"}]);
			let drawn = asked(json!({"role": "omp.ask.question", "text": "", "spans": spans}));
			assert_eq!(drawn.text, "Delete prod?", "{overlay}");
			assert!(drawn.answers_on_lock_screen(), "{overlay}: it shows whole");
			for blank in [
				json!({"role": "omp.ask.question", "text": ""}),
				json!({"role": "omp.ask.question", "text": "", "spans": spans, "title": "prod-1"}),
			] {
				let asked = asked(blank.clone());
				assert!(!asked.answers_on_lock_screen(), "{overlay} {blank}: {:?}", asked.text);
			}
		}
	}

	/// A permission sheet whose Deny and Allow have `actions`.
	fn permission(deny: &Value, allow: &Value) -> Value {
		let button = |key: &str, label: &str, actions: &Value| {
			json!({"id": format!("acts.{key}"), "k": "row",
				"p": {"role": "omp.btn", "tone": (key == "0").then_some("accent"), "actions": actions},
				"c": [{"id": format!("{key}.l"), "k": "text", "p": {"text": label}}]})
		};
		json!({"id": "s", "k": "col", "p": {"role": "omp.overlay.permission"}, "c": [
			{"id": "q", "k": "text", "p": {"role": "omp.ask.question", "text": "Run a command?"}},
			{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": [
				button("deny", "Deny", deny), button("0", "Allow", allow)
			]}
		]})
	}

	#[test]
	fn a_button_outside_tern_sends_what_a_click_on_it_sends() {
		let sheet = permission(&json!({"click": "reject"}), &json!({"click": "allow=once"}));
		let asked = prompted(&sheet, "");
		assert!(asked.answers_on_lock_screen());
		let allow =
			json!({"ev": "action", "sf": "s1", "id": "acts.0", "act": "allow", "value": "once"});
		assert_eq!(asked.events(Answer::Option(0)), std::slice::from_ref(&allow));
		assert_eq!(asked.events(Answer::Once), [allow]);
		assert_eq!(asked.events(Answer::Deny), [
			json!({"ev": "action", "sf": "s1", "id": "acts.deny", "act": "reject"})
		]);
	}

	#[test]
	fn a_button_only_tern_can_press_is_not_offered_outside() {
		let click = json!({"click": "click"});
		assert!(prompted(&permission(&click, &click), "").answers_on_lock_screen());
		// Nothing to press, and what Tern does by itself.
		for own in [json!({}), json!({"click": "copy"}), json!({"click": "agent:stop"})] {
			for sheet in [permission(&click, &own), permission(&own, &click)] {
				let asked = prompted(&sheet, "");
				assert!(!asked.answers_on_lock_screen(), "{own}");
			}
		}
	}

	#[test]
	fn a_marker_spelled_out_is_another_request_than_the_character_it_stands_for() {
		let tool = |target: &str| {
			let ask = json!({"always": false});
			let props = json!({"title": "Bash", "status": "ask", "target": target, "ask": ask});
			json!({"id": "n", "k": "tool", "p": props})
		};
		let labelled =
			|label: &str| questions("Run it?", json!([{"value": "y", "label": label}]), json!({}));
		for (hidden, spelled) in [
			(tool("rm a\u{200b}b"), tool("rm a<U+200B>b")),
			(labelled("a\u{200b}b"), labelled("a<U+200B>b")),
		] {
			let (hidden, spelled) = (prompted(&hidden, ""), prompted(&spelled, ""));
			assert_eq!((&hidden.text, &hidden.options), (&spelled.text, &spelled.options));
			assert_ne!(hidden, spelled);
			assert!(!hidden.asks_same(&spelled));
		}
	}

	#[test]
	fn a_request_no_program_reads_answers_to_has_no_buttons() {
		for listens in [true, false] {
			let mut screen = Screen::with_config(80, 24, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			let click = json!({"click": "click"});
			let sheet = permission(&click, &click);
			let open = json!({"id": "s1", "mode": "inline", "listen": listens});
			let frame = json!({"sf": "s1", "s": 1, "ops": [["add", "s", "s1", null, sheet]]});
			for (verb, body) in [("o", open), ("f", frame)] {
				screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
			}
			for asked in [prompt(&screen, ""), prompt_all(&screen, "")] {
				let asked = asked.expect("a permission");
				assert_eq!(asked.answerable(), listens);
				assert_eq!(asked.events(Answer::Once).is_empty(), !listens);
			}
		}
	}

	#[test]
	fn an_approval_in_a_form_is_answered_in_tern() {
		for (tag, answers) in [("div", true), ("form", false)] {
			let node = json!({"id": "f", "k": "el", "p": {"tag": tag}, "c": [
				{"id": "dry", "k": "el", "p": {"tag": "input", "type": "checkbox", "name": "dry", "checked": true}},
				{"id": "row", "k": "col", "c": [
					{"id": "t", "k": "tool", "p": {"title": "Bash", "target": "ls", "status": "ask", "ask": {"always": false}}}
				]}
			]});
			let screen = screen_with(&node);
			let asked = prompt(&screen, "").expect("an approval");
			assert_eq!(asked.text, "Bash ls?");
			assert_eq!(asked.answers_on_lock_screen(), answers, "{tag}");
			assert_eq!(asked.is_tool_approval(), answers, "{tag}: a notification's buttons");
			let card = prompt_all(&screen, "").expect("an approval");
			for asked in [asked, card] {
				for answer in [Answer::Once, Answer::Deny] {
					assert_eq!(
						asked.events(answer).is_empty(),
						!answers,
						"{tag}: its values are missing"
					);
				}
			}
		}
	}

	#[test]
	fn a_surface_opened_anew_under_the_same_id_asks_anew() {
		let click = json!({"click": "click"});
		let sheet = permission(&click, &click);
		let mut screen = screen_with(&sheet);
		let first = prompt(&screen, "").expect("a permission");
		let open = json!({"id": "s1", "mode": "inline"});
		let frame = json!({"sf": "s1", "s": 1, "ops": [["add", "s", "s1", null, sheet]]});
		for (verb, body) in [("c", json!({"id": "s1"})), ("o", open), ("f", frame)] {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		assert_ne!(prompt(&screen, "").expect("asked again"), first);
	}

	/// A questionnaire's one question `prompt` with `choices`, `more` merged in.
	fn questions(prompt: &str, choices: Value, more: Value) -> Value {
		let mut item = json!({"id": "a", "prompt": prompt, "choices": choices, "required": true});
		for (key, value) in more.as_object().expect("an object") {
			item[key] = value.clone();
		}
		json!({"id": "q", "k": "questions", "p": {"items": [item]}})
	}

	/// An ask sheet's question `text` over the option `rows`.
	fn sheet(text: &str, rows: &[Value]) -> Value {
		json!({"id": "ask", "k": "col", "p": {"role": "omp.overlay.ask"}, "c": [
			{"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": text}},
			{"id": "opts", "k": "list", "p": {"role": "omp.ask.options"}, "c": rows},
			{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": [
				{"id": "acts.submit", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}}
			]}
		]})
	}

	/// Option row `id` of an ask sheet, `more` merged into its props.
	fn row(id: &str, label: &str, more: Value) -> Value {
		let mut props = json!({"role": "omp.ask.option", "label": label});
		for (key, value) in more.as_object().expect("an object") {
			props[key] = value.clone();
		}
		json!({"id": id, "k": "item", "p": props})
	}

	/// Choices Yes and No.
	fn yes_no() -> Value {
		json!([{"value": "y", "label": "Yes"}, {"value": "n", "label": "No"}])
	}

	#[test]
	fn a_lock_screen_answers_a_short_question_it_shows_whole() {
		assert!(on_lock_screen(&questions("Run the tests now?", yes_no(), json!({}))));
		let described = json!({"description": "Takes a minute"});
		assert!(on_lock_screen(&questions("Run the tests now?", yes_no(), described)));
		let rows = [row("0", "Yes", json!({})), row("1", "No", json!({}))];
		assert!(on_lock_screen(&sheet("Run the tests now?", &rows)));
	}

	#[test]
	fn a_command_that_hides_a_character_shows_it_or_opens_in_tern() {
		let asked = |target: &str, kind: Option<&str>| {
			let mut props = json!({"title": "Bash", "status": "ask", "target": target});
			if let Some(kind) = kind {
				props["targetKind"] = json!(kind);
			}
			approval(props, "")
		};
		for kind in [Some("command"), None] {
			for (command, hides, marker) in [
				("rm a\u{ad}b", '\u{ad}', "<U+00AD>"),
				("rm a\u{200c}b", '\u{200c}', "<U+200C>"),
				("rm می\u{200c}خ", '\u{200c}', "<U+200C>"),
			] {
				let asked = asked(command, kind);
				let shown = asked.text.contains(marker) && !asked.text.contains(hides);
				assert!(shown || !asked.answers_on_lock_screen(), "{kind:?} {:?}", asked.text);
			}
		}
		let spelled = asked("rm می\u{200c}خ", None);
		assert!(spelled.text.contains('\u{200c}'), "no command, so it is spelled: {spelled:?}");
		assert!(!spelled.answers_on_lock_screen());
	}

	#[test]
	fn answers_that_hide_a_character_or_look_alike_open_in_tern() {
		let asked = |labels: &[&str]| {
			let choices = labels
				.iter()
				.enumerate()
				.map(|(i, label)| json!({"value": i.to_string(), "label": label}))
				.collect();
			on_lock_screen(&questions("Run it?", choices, json!({})))
		};
		assert!(asked(&["می\u{200c}دهم", "نه"]), "as Persian spells it");
		for labels in [
			["a\u{200c}b", "No"],
			["\u{200c}Yes", "No"],
			["می\u{200c}", "نه"],
			["क्\u{200c}", "No"],
			["a\u{ad}b", "No"],
		] {
			let shown = labels.map(|label| marked(label, HiddenText::Mark).into_owned());
			assert!(!asked(&labels) || shown[0].contains("<U+"), "{labels:?} hides a character");
		}
		assert!(!asked(&["می\u{200c}دهم", "میدهم"]), "they look the same");
		assert!(!asked(&["Yes", "Yes"]), "they look the same");
		for (one, other) in [
			("Prod A", "Prod \u{410}"),
			("\u{958}", "\u{915}\u{93c}"),
			("Prod O", "Prod 0"),
			("Prod l", "Prod I"),
			("burn", "bum"),
			("v1", "ｖ１"),
			("a-b", "a\u{2013}b"),
			("é", "\u{435}\u{301}"),
			("\u{ef}", "\u{457}"),
			("\u{53e3}", "\u{30ed}"),
			// A syllable is compared by its letters, Hangul's too.
			("\u{c774}", "o\u{4e28}"),
			("\u{643}", "\u{6a9}"),
			// Drawn in another order than spelled: a digit beside a Hebrew letter,
			// two Hebrew letters like Latin ones, brackets.
			("v1\u{5d0}", "v\u{5d0}1"),
			("\u{5d5}\u{5e1}", "ol"),
			("\u{5d0}(\u{5d1})", "(\u{5d1})\u{5d0}"),
			// No characters: a font draws the same box for both.
			("\u{38b}", "\u{38d}"),
			("\u{e3b}", "\u{e3c}"),
		] {
			assert!(!asked(&[one, other]), "{one:?} and {other:?} look the same");
		}
		for (one, other) in
			[("Yes", "No"), ("Prod A", "Prod B"), ("è", "é"), ("か", "が"), ("가", "까"), ("כן", "לא")]
		{
			assert!(asked(&[one, other]), "{one:?} and {other:?} do not");
		}
	}

	#[test]
	fn android_knows_the_same_characters() {
		let java =
			include_str!("../../../lib/platform/src/android/java/so/stencil/platform/HeadsUp.java");
		let (_, list) = java.split_once("String KNOWN =").expect("the list");
		let (list, _) = list.split_once("\";").expect("its end");
		let known: Vec<char> = list
			.split("\\u")
			.skip(1)
			.map(|code| u32::from_str_radix(&code[..4], 16).expect("a code"))
			.map(|code| char::from_u32(code).expect("a character"))
			.collect();
		let ours: Vec<char> = KNOWN
			.iter()
			.flat_map(|&(first, last)| [first, last])
			.collect();
		assert_eq!(known, ours);
		assert!(!known.iter().any(|&c| stencil_ui::text::is_hidden(c)));
	}

	#[test]
	fn a_code_that_is_no_character_is_not_known() {
		let unassigned: Vec<char> = KNOWN
			.iter()
			.flat_map(|&(first, last)| first..=last)
			.filter(|&c| general_category(u32::from(c)) == GeneralCategory::Unassigned)
			.collect();
		assert!(unassigned.is_empty(), "{unassigned:?}");
	}

	#[test]
	fn an_ellipsis_an_answer_was_sent_with_is_no_cut() {
		let choices = json!([{"value": "y", "label": "Yes"}, {"value": "l", "label": "Later…"}]);
		assert!(on_lock_screen(&questions("Run the tests now?", choices, json!({}))));
		let rows = [row("0", "Yes", json!({})), row("1", "Later…", json!({}))];
		assert!(on_lock_screen(&sheet("Run the tests now?", &rows)));
	}

	#[test]
	fn a_question_whose_description_does_not_show_whole_opens_in_tern() {
		for description in [
			format!("cargo test && {} && rm -rf /srv/www", "true && ".repeat(12)),
			String::from("Runs rm -rf /srv/www on the build host"),
			String::from("Safe. rm -rf /srv"),
			String::from("Runs `rm *`"),
		] {
			let more = json!({"description": description});
			assert!(!on_lock_screen(&questions("Run this?", yes_no(), more)), "{description}");
		}
	}

	#[test]
	fn an_option_that_says_more_than_its_label_opens_in_tern() {
		let choices = json!([
			{"value": "y", "label": "Yes"}, {"value": "n", "label": "No", "detail": "Deletes it"}
		]);
		assert!(!on_lock_screen(&questions("Keep it?", choices, json!({}))));
		for more in [
			json!({"detail": "Deletes it"}),
			json!({"detail": {"t": "Deletes it"}}),
			json!({"value": {"t": "Deletes it"}}),
		] {
			for (first, second) in [(json!({}), more.clone()), (more.clone(), json!({}))] {
				let rows = [row("0", "Yes", first), row("1", "No", second)];
				assert!(!on_lock_screen(&sheet("Keep it?", &rows)), "{more}");
			}
		}
	}

	#[test]
	fn answers_that_take_a_note_stay_on_the_card_and_open_in_tern_elsewhere() {
		let note = || json!({"actions": {"menu": ["note"]}});
		for (yes, no) in [(note(), note()), (note(), json!({})), (json!({}), note())] {
			let ask = sheet("Keep it?", &[row("0", "Yes", yes), row("1", "No", no)]);
			let card = prompt_all(&screen_with(&ask), "").expect("a question");
			assert_eq!(card.options, ["Yes", "No"]);
			assert_eq!(card.events(Answer::Option(1)), [
				json!({"ev": "select", "sf": "s1", "id": "opts", "item": "1"}),
				json!({"ev": "action", "sf": "s1", "id": "acts.submit", "act": "click"}),
			]);
			assert!(!on_lock_screen(&ask));
		}
	}

	#[test]
	fn a_question_with_an_answer_that_does_not_show_opens_in_tern() {
		let four = json!([
			{"value": "a", "label": "A"}, {"value": "b", "label": "B"},
			{"value": "c", "label": "C"}, {"value": "d", "label": "D"}
		]);
		assert!(!on_lock_screen(&questions("Which?", four, json!({}))), "a fourth");
		let plain = json!([{"value": "y", "label": "Yes"}, "No"]);
		assert!(!on_lock_screen(&questions("Which?", plain, json!({}))), "one without a label");
		let blank = json!([{"value": "wipe", "label": " "}, {"value": "n", "label": "No"}]);
		assert!(!on_lock_screen(&questions("Keep it?", blank, json!({}))), "a blank one");
		let other = json!({"other": {"placeholder": "Something else"}});
		assert!(!on_lock_screen(&questions("Which?", yes_no(), other)), "a typed one");
		let mut own = questions("Keep it?", yes_no(), json!({}));
		own["p"]["submit"] = json!("Submit and delete the rest");
		assert!(!on_lock_screen(&own), "what submitting it says");
		let mut rows = ["A", "B", "C", "D"].map(|label| row(label, label, json!({})));
		assert!(!on_lock_screen(&sheet("Which?", &rows)), "a fourth");
		assert!(on_lock_screen(&sheet("Which?", &rows[..3])), "three show");
		rows[2]["p"]["role"] = json!("omp.ask.other");
		assert!(!on_lock_screen(&sheet("Which?", &rows[..3])), "a typed one");
		let rows = [row("opts/0", "Yes", json!({})), row("opts/other", "Other…", json!({}))];
		assert!(!on_lock_screen(&sheet("Keep it?", &rows)), "typed, by its id");
		assert_eq!(prompted(&sheet("Keep it?", &rows), "").options, ["Yes"]);
		for required in [json!(false), Value::Null] {
			let skips = json!({"required": required});
			assert!(!on_lock_screen(&questions("Keep it?", yes_no(), skips)), "Skip");
		}
		for (key, label) in [("cancel", "Cancel"), ("skip", "Skip"), ("note", "Note")] {
			let mut ask = submits("Submit", json!({}));
			ask["c"][2]["c"]
				.as_array_mut()
				.expect("buttons")
				.push(json!(
					{"id": format!("acts.{key}"), "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
						{"id": "more", "k": "text", "p": {"text": label}}
					]}
				));
			assert!(!on_lock_screen(&ask), "{label}");
		}
	}

	#[test]
	fn a_question_or_answer_the_lock_screen_would_cut_opens_in_tern() {
		assert!(!on_lock_screen(&questions("", yes_no(), json!({}))), "nothing is asked");
		let long = "Remove every release older than a week from the build host now?";
		assert!(!on_lock_screen(&questions(long, yes_no(), json!({}))));
		let rows = [row("0", "Yes", json!({})), row("1", "No", json!({}))];
		assert!(!on_lock_screen(&sheet(long, &rows)));
		let wide =
			json!([{"value": "y", "label": "Yes, on all hosts"}, {"value": "n", "label": "No"}]);
		assert!(!on_lock_screen(&questions("Remove it?", wide, json!({}))));
	}

	#[test]
	fn a_question_shown_without_part_of_it_opens_in_tern() {
		for text in ["Run `rm *`?", "Open [the docs](https://example.com)?", "Run \u{f489} it?"] {
			assert!(!on_lock_screen(&questions(text, yes_no(), json!({}))), "{text:?}");
			let rows = [row("0", "Yes", json!({})), row("1", "No", json!({}))];
			assert!(!on_lock_screen(&sheet(text, &rows)), "{text:?}");
		}
	}

	#[test]
	fn markers_count_toward_what_fits() {
		let hidden = "\u{200b}".repeat(6);
		let text = format!("Run{hidden} it?");
		assert!(!on_lock_screen(&questions(&text, yes_no(), json!({}))), "the question");
		let more = json!({"description": format!("now{hidden}")});
		assert!(!on_lock_screen(&questions("Run it?", yes_no(), more)), "the description");
		let label = format!("Yes{hidden}");
		let choices = json!([{"value": "y", "label": label}, {"value": "n", "label": "No"}]);
		assert!(!on_lock_screen(&questions("Run it?", choices, json!({}))), "an answer");
	}

	/// [`sheet`]'s submit button, saying `label`, `more` merged into its props.
	fn submits(label: &str, more: Value) -> Value {
		let mut ask = sheet("Keep it?", &[row("0", "Yes", json!({})), row("1", "No", json!({}))]);
		let button = &mut ask["c"][2]["c"][0];
		for (key, value) in more.as_object().expect("an object") {
			button["p"][key] = value.clone();
		}
		button["c"] = json!([
			{"id": "acts.submit.label", "k": "text", "p": {"text": label}},
			{"id": "acts.submit.keys", "k": "kbd", "p": {"keys": ["enter"]}}
		]);
		ask
	}

	#[test]
	fn an_ask_whose_submit_button_says_more_opens_in_tern() {
		assert!(on_lock_screen(&submits("Submit", json!({}))));
		assert!(on_lock_screen(&submits("Submit", json!({"title": "Submit  enter"}))));
		assert!(!on_lock_screen(&submits("Submit and delete the rest", json!({}))), "its label");
		let more = json!({"title": "Submit and delete the rest"});
		assert!(!on_lock_screen(&submits("Submit", more)), "its tooltip");
	}

	#[test]
	fn a_button_whose_keycap_names_no_key_opens_in_tern() {
		let submit = |keys: &Value, title: &str| {
			let mut ask = submits("Submit", json!({"title": title}));
			ask["c"][2]["c"][0]["c"][1]["p"]["keys"] = keys.clone();
			on_lock_screen(&ask)
		};
		let allow = |keys: &Value| {
			let sheet = json!({"id": "s", "k": "col", "p": {"role": "omp.overlay.permission"}, "c": [
				{"id": "q", "k": "text", "p": {"role": "omp.ask.question", "text": "Run a command?"}},
				{"id": "acts", "k": "row", "p": {"role": "omp.actions"}, "c": [
					{"id": "acts.deny", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
						{"id": "deny.l", "k": "text", "p": {"text": "Deny"}}
					]},
					{"id": "acts.0", "k": "row", "p": {"role": "omp.btn", "actions": {"click": "click"}}, "c": [
						{"id": "0.l", "k": "text", "p": {"text": "Allow"}},
						{"id": "0.k", "k": "kbd", "p": {"keys": keys}}
					]}
				]}
			]});
			prompted(&sheet, "").answers_on_lock_screen()
		};
		for keys in [json!([]), json!(["Enter"]), json!(["f5"]), json!(["ctrl", "shift", "y"])] {
			assert!(submit(&keys, "") && allow(&keys), "{keys}");
		}
		for keys in [
			json!(["and all later commands"]),
			json!(["enter", "and all later commands"]),
			json!([{"t": "and all later commands"}]),
			json!(["a", "l", "l"]),
			json!(["\u{5168}"]),
		] {
			assert!(!submit(&keys, "") && !allow(&keys), "{keys}");
		}
		let words = "and delete the rest";
		assert!(!submit(&json!([words]), &format!("Submit  {words}")), "its tooltip says it too");
		let mut two = submits("Submit", json!({}));
		two["c"][2]["c"][0]["c"]
			.as_array_mut()
			.expect("a label and a keycap")
			.push(json!({"id": "more", "k": "kbd", "p": {"keys": ["a"]}}));
		assert!(!on_lock_screen(&two), "a second keycap");
	}

	#[test]
	fn a_questionnaires_own_hint_opens_it_in_tern() {
		for (variant, hint, shows) in [
			("inline", "", true),
			("inline", "Yes also deletes the staging host", false),
			("steps", "Yes also deletes the staging host", false),
		] {
			let mut asked = questions("Keep it?", yes_no(), json!({}));
			asked["p"]["variant"] = json!(variant);
			asked["p"]["hint"] = json!(hint);
			assert_eq!(on_lock_screen(&asked), shows, "{variant} {hint:?}");
		}
	}

	#[test]
	fn an_answer_to_an_inline_questionnaire_sends_what_its_chip_does() {
		let change = json!({"ev": "change", "sf": "s1", "id": "q", "item": "a", "value": "y"});
		let submit =
			json!({"ev": "action", "sf": "s1", "id": "q", "act": "submit", "value": {"a": "y"}});
		let next = json!({"ev": "action", "sf": "s1", "id": "q", "act": "next", "item": "a"});
		for (variant, several, then) in [
			("inline", false, None),
			("inline", true, None),
			("steps", false, Some(submit)),
			("steps", true, Some(next)),
		] {
			let mut asked = questions("Keep it?", yes_no(), json!({}));
			asked["p"]["variant"] = json!(variant);
			if several {
				let second = json!({"id": "b", "prompt": "Delete it?", "choices": yes_no()});
				asked["p"]["items"]
					.as_array_mut()
					.expect("items")
					.push(second);
			}
			let sent: Vec<Value> = std::iter::once(change.clone()).chain(then).collect();
			assert!(on_lock_screen(&asked), "{variant} {several}");
			assert_eq!(prompted(&asked, "").events(Answer::Option(0)), sent, "{variant} {several}");
		}
	}

	#[test]
	fn a_choice_that_is_no_answer_opens_in_tern_unless_its_chip_sends_the_same() {
		for (variant, value, answers) in
			[("steps", "", false), ("steps", " ", false), ("inline", "", true)]
		{
			let choices = json!([{"value": value, "label": "None"}, {"value": "y", "label": "Yes"}]);
			let mut asked = questions("Keep it?", choices, json!({}));
			asked["p"]["variant"] = json!(variant);
			assert_eq!(on_lock_screen(&asked), answers, "{variant} {value:?}");
		}
	}

	#[test]
	fn a_list_of_several_questions_opens_in_tern() {
		let mut asked = questions("Keep it?", yes_no(), json!({}));
		let second =
			json!({"id": "b", "prompt": "Delete it?", "choices": yes_no(), "required": true});
		asked["p"]["items"]
			.as_array_mut()
			.expect("items")
			.push(second);
		assert!(on_lock_screen(&asked), "one at a time");
		asked["p"]["answers"] = json!({"a": "y"});
		for step in [json!(1), json!(1.0)] {
			asked["p"]["step"] = step;
			assert_eq!(prompted(&asked, "").text, "Delete it?", "the one Tern shows");
			assert!(!on_lock_screen(&asked), "the last also submits the answers before it");
		}
		asked["p"]["step"] = json!(0);
		asked["p"]["variant"] = json!("list");
		assert!(!on_lock_screen(&asked), "all at once");
	}

	#[test]
	fn bare_strings_among_spans_are_read_as_drawn() {
		let asked = |label: Value, question: Value| {
			let mut ask = sheet("", &[row("0", "Yes", json!({})), row("1", "No", json!({}))]);
			ask["c"][0] =
				json!({"id": "q", "k": "text", "p": {"role": "omp.ask.question", "spans": question}});
			ask["c"][1]["c"][0]["p"]["label"] = label;
			on_lock_screen(&ask)
		};
		assert!(asked(json!(["Yes"]), json!(["Keep ", {"t": "it?"}])));
		let more = json!([{"t": "Yes"}, ", and delete the staging host"]);
		assert!(!asked(more, json!(["Keep it?"])), "an answer");
		let more = json!([{"t": "Keep it?"}, " All others are deleted for good right now"]);
		assert!(!asked(json!(["Yes"]), more), "the question");
	}

	#[test]
	fn a_style_that_changes_how_words_read_opens_in_tern() {
		for (style, plain) in [
			("muted", true),
			("strong path", true),
			("toolTitle", true),
			("a style Tern drops", true),
			("strike", false),
			("del", false),
			("muted del", false),
			("hide", false),
			("icon", false),
			("typo", false),
			("key", false),
			("muted key", false),
		] {
			let target = json!([{"t": "deploy "}, {"t": "prod", "s": style}]);
			let asked = approval(json!({"title": "Bash", "status": "ask", "target": target}), "");
			assert_eq!(asked.answers_on_lock_screen(), plain, "{style}");
			assert!(!plain || asked.text == "Bash deploy prod?", "{style}");
		}
	}

	#[test]
	fn an_approval_a_node_draws_otherwise_opens_in_tern() {
		let shows = |kind: &str, more: Value| {
			let mut props = json!({"status": "ask", "ask": {"always": false}});
			for (key, value) in more.as_object().expect("an object") {
				props[key] = value.clone();
			}
			prompted(&json!({"id": "t", "k": kind, "p": props}), "").answers_on_lock_screen()
		};
		let spans = json!([{"t": "Delete prod?"}]);
		assert!(shows("tool", json!({"title": "Bash", "target": "ls"})));
		assert!(shows("text", json!({"text": "Allow edit?"})));
		assert!(shows("text", json!({"text": "", "spans": spans})), "its spans");
		for (kind, more) in [
			("text", json!({"title": "Bash", "target": "ls", "text": "", "spans": spans})),
			("text", json!({"title": "Bash", "target": "ls"})),
			("text", json!({"text": "Allow edit?", "spans": spans})),
			("md", json!({"text": "Allow edit?"})),
			("text", json!({"text": "Allow edit?", "label": "as root"})),
			("text", json!({"text": "Allow edit?", "md": "as root"})),
			("text", json!({"text": "Allow edit?", "spans": "as root"})),
			("text", json!({"text": "", "spans": spans, "label": "as root"})),
			("tool", json!({"text": "Allow edit?"})),
			("tool", json!({"title": "Bash", "target": "ls", "text": "", "label": "as root"})),
			("tool", json!({"title": "Bash", "target": "ls", "text": "", "md": "as root"})),
			("tool", json!({"title": "Bash", "target": "ls", "text": [{"t": "as root"}]})),
			("tool", json!({"title": "Bash", "target": "ls", "spans": "as root"})),
			("tool", json!({"name": "write", "title": "IRC", "target": "ls"})),
			("tool", json!({"name": "wait", "title": "Bash", "target": "ls", "preview": "children"})),
		] {
			assert!(!shows(kind, more.clone()), "{kind} {more}");
		}
	}

	#[test]
	fn a_text_its_node_does_not_draw_opens_in_tern() {
		let rows = || [row("0", "Yes", json!({})), row("1", "No", json!({}))];
		for (at, key, undrawn) in [
			("/c/0/p", "text", "md"),
			("/c/0/p", "text", "spans"),
			("/c/1/c/0/p", "label", "text"),
			("/c/1/c/0/p", "label", "spans"),
		] {
			let mut ask = sheet("Keep it?", &rows());
			let props = ask.pointer_mut(at).expect("a node");
			let text = props.as_object_mut().and_then(|p| p.remove(key));
			props[undrawn] = text.expect("a text");
			assert!(!on_lock_screen(&ask), "{at} {undrawn}");
		}
	}

	#[test]
	fn a_question_drawn_as_markdown_opens_in_tern() {
		let rows = [row("0", "Yes", json!({})), row("1", "No", json!({}))];
		for text in [
			"Keep snake_case, (all) of it?",
			"Delete 3 files: a, b and c?",
			"Bash-Skript l\u{f6}schen?",
		] {
			assert!(on_lock_screen(&sheet(text, &rows)), "{text:?}");
		}
		for text in [
			"Deploy ~~prod~~ now?",
			"Keep _all_ of it?",
			"Pay $5 or $6$?",
			"1. Deploy now?",
			"+ Deploy now?",
			"Keep it [INFERENCE]?",
			"Keep a &amp; b?",
			"Open www.example.com?",
			"Keep it :fire: now?",
		] {
			assert!(!on_lock_screen(&sheet(text, &rows)), "{text:?}");
		}
	}

	#[test]
	fn anything_else_an_ask_sheet_draws_opens_it_in_tern() {
		let rows = || [row("0", "Yes", json!({})), row("1", "No", json!({}))];
		for (at, more) in [
			("/p", json!({"title": "Deletes the staging host"})),
			("/p", json!({"head": "Deletes the staging host"})),
			("/p", json!({"later": "a prop Tern does not know"})),
			("/c/0/p", json!({"title": "Deletes the staging host"})),
			("/c/0/p", json!({"spans": ["Deletes the staging host"]})),
			("/c/1/p", json!({"empty": "Deletes the staging host"})),
			("/c/1/c/0/p", json!({"text": "Deletes the staging host"})),
			("/c/1/c/0/p", json!({"hint": ["Deletes the staging host"]})),
			("/c/1/c/0/p", json!({"icon": "trash"})),
			("/c/1/c/0/p", json!({"label": [{"t": "Yes", "s": "strike"}]})),
			("/c/1/c/0/p", json!({"label": [{"t": "Yes", "title": "Deletes it"}]})),
			("/c/1/c/0/p", json!({"actions": {"menu": ["note"]}})),
			("/c/2/p", json!({"title": "Deletes the staging host"})),
			("/p", json!({"actions": {"menu": [{"id": "all", "label": "Keep all"}]}})),
			("/c/0/p", json!({"actions": {"click": "all"}})),
			("/c/1/c/0/p", json!({"actions": {"menu": [{"id": "all", "label": "Keep all"}]}})),
			("/c/2/c/0/p", json!({"actions": {"click": "submit", "menu": ["all"]}})),
		] {
			let mut ask = sheet("Keep it?", &rows());
			assert!(on_lock_screen(&ask));
			let props = ask.pointer_mut(at).expect("a node");
			for (key, value) in more.as_object().expect("an object") {
				props[key] = value.clone();
			}
			assert!(!on_lock_screen(&ask), "{at} {more}");
		}
		let mut placed = sheet("Keep it?", &rows());
		placed["p"]["gap"] = json!("md");
		placed["c"][1]["p"]["selected"] = json!("0");
		placed["c"][1]["c"][0]["p"]["tone"] = json!("success");
		placed["p"]["actions"] = json!({"outside": "cancel"});
		placed["c"][2]["c"][0]["p"]["actions"] = json!({"click": "submit"});
		assert!(on_lock_screen(&placed), "a prop that only places, colours or wires");
	}
}
