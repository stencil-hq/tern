//! Command grammars read lines of words and spell commands back.
//!
//! They serve scenario scripts (`stencil-harness`), the
//! command sets extensions own ([`CommandSet`]) and any other word-based
//! command line.
//!
//! A line is [`Token`]s ([`tokenize`]): bare words and `"quoted"` strings, up
//! to a `#` comment. A [`Grammar`] reads tokens into a command, spells it back
//! with `Display` (so `to_string` reads back to the same command) and lists
//! its [`Form`]s for help and error messages.
//!
//! `#[derive(Grammar)]` makes an enum one, each variant saying its form with
//! `#[op("…")]` and what it does with its doc comment's first paragraph:
//!
//! ```ignore
//! #[derive(Grammar)]
//! pub enum World {
//! 	/// Waits until every pane shows its prompt.
//! 	#[op("ready")]
//! 	Ready,
//! 	/// Sets the window glass's opacity.
//! 	#[op("glass {opacity}")]
//! 	Glass(Opacity),
//! 	/// Opens the command palette, typing the query when one is given.
//! 	#[op("palette [{query}]")]
//! 	Palette(Option<String>),
//! 	/// Tabs and navigation: their commands are this one's.
//! 	#[op(flatten)]
//! 	Nav(Nav),
//! }
//!
//! let glass: World = "glass 80".parse()?;
//! assert_eq!(glass.to_string(), "glass 80");
//! for form in World::usage() {
//! 	println!("{form}: {}", form.help()); // `glass <opacity>: Sets the window glass's opacity.`
//! }
//! ```
//!
//! A form is words, arguments and optional groups:
//! - `word`: that word.
//! - `{name}`: one token, read with `FromStr` and spelled with `Display` into a
//!   field that is an [`Arg`]; help spells it `<name>`, or the choices of a
//!   derived grammar (`right|down`).
//! - `{name...}`: every remaining token (none or more) read as one line, for a
//!   field whose own grammar reads them; last in the form.
//! - `[…]`: optional, tried with its pieces first; its arguments are `Option`
//!   fields, spelled back when they are `Some`.
//!
//! Named fields bind the arguments of their names; tuple fields bind them in
//! order (the names are what help calls them). `#[op(flatten)]` hands the
//! line to the variant's one field, another grammar whose commands become
//! this one's. The derive also implements `FromStr`, `Display` and [`Arg`]
//! (whose choices are the forms).
//!
//! Forms are tried in order; the first whose words match and whose arguments
//! read wins. A failure names the argument that did not read in a form whose
//! first word matched, else lists the forms that start with the line's first
//! word ([`expected`]).

use std::{fmt, num::NonZero, ops::ControlFlow, slice, str::FromStr};

pub use stencil_macros::Grammar;
use stencil_platform::Vec2;

/// One token of a line: its text and whether it was a quoted string.
#[derive(Clone, Debug)]
pub struct Token {
	/// Unescaped text.
	pub text:   String,
	/// Written as a `"…"` string (never a number or keyword).
	pub quoted: bool,
}

/// Splits a line into tokens, stopping at a `#` comment. Strings take `\"`,
/// `\\`, `\n` (newline) and `\t` (tab) escapes.
///
/// # Errors
/// A string runs to the end of the line.
pub fn tokenize(line: &str) -> Result<Vec<Token>, String> {
	let mut out = Vec::new();
	let mut chars = line.chars().peekable();
	while let Some(&c) = chars.peek() {
		match c {
			' ' | '\t' => {
				chars.next();
			},
			'#' => break,
			'"' => {
				chars.next();
				let mut text = String::new();
				loop {
					match chars.next() {
						None => {
							return Err(stencil_i18n::tr!("grammar.unterminated_string").into_owned());
						},
						Some('"') => break,
						Some('\\') => match chars.next() {
							Some('n') => text.push('\n'),
							Some('t') => text.push('\t'),
							Some(d) => text.push(d),
							None => {
								return Err(stencil_i18n::tr!("grammar.unterminated_string",).into_owned());
							},
						},
						Some(d) => text.push(d),
					}
				}
				out.push(Token { text, quoted: true });
			},
			_ => {
				let mut text = String::new();
				while let Some(&d) = chars.peek() {
					if d == ' ' || d == '\t' {
						break;
					}
					text.push(d);
					chars.next();
				}
				out.push(Token { text, quoted: false });
			},
		}
	}
	Ok(out)
}

/// Writes a quoted string, escaped as [`tokenize`] reads it back.
pub fn quoted(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
	f.write_str("\"")?;
	for ch in s.chars() {
		match ch {
			'"' | '\\' => write!(f, "\\{ch}")?,
			'\n' => f.write_str("\\n")?,
			'\t' => f.write_str("\\t")?,
			ch => write!(f, "{ch}")?,
		}
	}
	f.write_str("\"")
}

/// Writes a single-token argument: bare when it tokenizes back to itself
/// (a `#` starts a comment only at a word's start), quoted otherwise.
pub fn word(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
	let bare = !s.is_empty() && !s.starts_with(['"', '#']) && !s.contains([' ', '\t', '\n', '\r']);
	if bare { f.write_str(s) } else { quoted(f, s) }
}

/// A command grammar reads tokens, spells commands back and lists their forms.
///
/// `#[derive(Grammar)]` makes one (see the
/// module docs); an app's scenario commands are one (`stencil-harness`'s
/// `World`).
pub trait Grammar: fmt::Display + Sized {
	/// Its forms, in the order [`Grammar::claim`] tries them.
	const FORMS: &'static [Form];

	/// Reads a line one of its forms claims: one whose words before its
	/// first argument all start the line (`sqlite structure …`), so grammars
	/// sharing a first word claim only their own lines; `None` when none
	/// does. What `#[op(flatten)]` asks the flattened grammar.
	///
	/// # Errors
	/// The inner `Err` says why a claimed line does not read.
	fn claim(tokens: &[Token]) -> Option<Result<Self, String>>;

	/// Reads a line: what [`Grammar::claim`] reads, else an error listing the
	/// forms when the line's first word starts some of them; `None` when it
	/// starts none.
	///
	/// # Errors
	/// The inner `Err` says why the line does not read.
	fn from_tokens(tokens: &[Token]) -> Option<Result<Self, String>> {
		Self::claim(tokens).or_else(|| {
			let head = tokens.first()?.text.as_str();
			Form::lines(Self::FORMS)
				.any(|form| form.head() == Some(head))
				.then(|| Err(expected(Self::FORMS, tokens)))
		})
	}

	/// Every form, flattened grammars' in place: what help lists.
	fn usage() -> Lines {
		Form::lines(Self::FORMS)
	}
}

/// A value a form's `{argument}` takes: read with `FromStr`, spelled with
/// `Display`.
pub trait Arg: FromStr<Err: fmt::Display> + fmt::Display {
	/// The spellings it takes, which help shows in place of `<name>`
	/// (`right|down`): a derived grammar's forms; empty for any text.
	const CHOICES: &'static [Form] = &[];

	/// Reads one token (`{name}`): its text, with `FromStr`. A derived
	/// grammar reads the token itself, so a quoted word stays one word.
	///
	/// # Errors
	/// What `FromStr` says of it.
	fn from_word(token: &Token) -> Result<Self, String> {
		token.text.parse().map_err(|e: Self::Err| e.to_string())
	}

	/// Reads the rest of a line (`{name...}`): the tokens spelled back as a
	/// line, for a grammar that reads them; [`String`] takes their text.
	///
	/// # Errors
	/// What `FromStr` says of them.
	fn from_rest(tokens: &[Token]) -> Result<Self, String> {
		Spelled(tokens)
			.to_string()
			.parse()
			.map_err(|e: Self::Err| e.to_string())
	}

	/// Writes the value in a `{name...}` place, so [`Arg::from_rest`] reads it
	/// back; nothing for none.
	fn spell_rest(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(self, f)
	}
}

/// Text: one token, or in a `{name...}` place the remaining tokens' text
/// joined by spaces (`assistant ask what is this` asks `what is this`).
impl Arg for String {
	fn from_rest(tokens: &[Token]) -> Result<Self, String> {
		let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
		Ok(texts.join(" "))
	}

	fn spell_rest(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if self.is_empty() {
			Ok(())
		} else {
			word(f, self)
		}
	}
}

/// Implements [`Arg`] for types any text may spell.
macro_rules! args {
	($($ty:ty),* $(,)?) => {
		$(impl Arg for $ty {})*
	};
}

args!(
	char,
	f32,
	f64,
	i8,
	i16,
	i32,
	i64,
	isize,
	u8,
	u16,
	u32,
	u64,
	usize,
	NonZero<u8>,
	NonZero<u16>,
	NonZero<u32>,
	NonZero<u64>,
	NonZero<usize>,
);

/// A switch argument: `on` or `off` (`procs tree on`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum OnOff {
	/// On.
	#[op("on")]
	On,
	/// Off.
	#[op("off")]
	Off,
}

impl OnOff {
	/// Whether it is on.
	pub const fn on(self) -> bool {
		matches!(self, Self::On)
	}
}

impl From<bool> for OnOff {
	fn from(on: bool) -> Self {
		if on { Self::On } else { Self::Off }
	}
}

/// How a grammar's command is spelled: one row of help.
#[derive(Clone, Copy, Debug)]
pub enum Form {
	/// A derived command (`#[op("glass {opacity}")]`).
	Line {
		/// Its words, arguments and optional groups, in order.
		pieces: &'static [Piece],
		/// What it does (the variant's doc).
		help:   &'static str,
	},
	/// A hand-written grammar's command, as help spells it.
	Text {
		/// Its first word (`browser`).
		head:      &'static str,
		/// The rest of its spelling (`open ["<address>"]|address`).
		args:      &'static str,
		/// Its description, or a message key with `translate`.
		help:      &'static str,
		/// Resolves a description's message key.
		translate: Option<fn(&str) -> std::borrow::Cow<'static, str>>,
	},
	/// Another grammar's forms in place (`#[op(flatten)]`).
	Flat(&'static [Self]),
}

impl Form {
	/// A hand-written grammar's command ([`Form::Text`]).
	pub const fn text(head: &'static str, args: &'static str, help: &'static str) -> Self {
		Self::Text { head, args, help, translate: None }
	}

	/// A hand-written command with a localized description; its syntax is
	/// unchanged.
	pub const fn localized(
		head: &'static str,
		args: &'static str,
		help: &'static str,
		translate: fn(&str) -> std::borrow::Cow<'static, str>,
	) -> Self {
		Self::Text { head, args, help, translate: Some(translate) }
	}

	/// The word it starts with; `None` when it starts with an argument or
	/// flattens another grammar.
	pub const fn head(&self) -> Option<&'static str> {
		match *self {
			Self::Line { pieces: [Piece::Word(word), ..], .. } => Some(*word),
			Self::Text { head, .. } => Some(head),
			Self::Line { .. } | Self::Flat(_) => None,
		}
	}

	/// What it does; empty for [`Form::Flat`].
	pub fn help(&self) -> std::borrow::Cow<'static, str> {
		match *self {
			Self::Text { help, translate: Some(translate), .. } => translate(help),
			Self::Line { help, .. } | Self::Text { help, .. } => help.into(),
			Self::Flat(_) => "".into(),
		}
	}

	/// `forms` with every [`Form::Flat`] spread in place.
	pub fn lines(forms: &'static [Self]) -> Lines {
		Lines { stack: vec![forms.iter()] }
	}

	/// Whether `tokens` start with the words the form starts with (all of
	/// them, up to its first argument); never for a form starting with an
	/// argument.
	fn starts(&self, tokens: &[Token]) -> bool {
		match self {
			Self::Line { pieces, .. } => {
				let words = prefix(pieces);
				!words.is_empty() && starts(words, tokens)
			},
			Self::Text { head, .. } => tokens.first().is_some_and(|t| t.text == *head),
			Self::Flat(_) => false,
		}
	}
}

/// The words `pieces` start with, up to the first argument.
fn prefix(pieces: &[Piece]) -> &[Piece] {
	let n = pieces
		.iter()
		.take_while(|p| matches!(p, Piece::Word(_)))
		.count();
	&pieces[..n]
}

/// Whether `tokens` start with `words` ([`prefix`]).
fn starts(words: &[Piece], tokens: &[Token]) -> bool {
	words.len() <= tokens.len()
		&& words
			.iter()
			.zip(tokens)
			.all(|(word, token)| matches!(word, Piece::Word(w) if *w == token.text))
}

/// The spelling help shows: `split right|down`, `palette [<query>]`.
impl fmt::Display for Form {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Line { pieces, .. } => spell_pieces(f, pieces),
			Self::Text { head, args: "", .. } => f.write_str(head),
			Self::Text { head, args, .. } => write!(f, "{head} {args}"),
			Self::Flat(forms) => spell_choices(f, forms),
		}
	}
}

/// The forms of a grammar with flattened grammars' spread in place
/// ([`Form::lines`]).
pub struct Lines {
	/// The forms left at each depth of flattening.
	stack: Vec<slice::Iter<'static, Form>>,
}

impl Iterator for Lines {
	type Item = &'static Form;

	fn next(&mut self) -> Option<&'static Form> {
		loop {
			match self.stack.last_mut()?.next() {
				None => {
					self.stack.pop();
				},
				Some(Form::Flat(inner)) => self.stack.push(inner.iter()),
				Some(form) => return Some(form),
			}
		}
	}
}

/// One piece of a [`Form::Line`].
#[derive(Clone, Copy, Debug)]
pub enum Piece {
	/// A word, as written.
	Word(&'static str),
	/// One token read into an argument (`{name}`).
	Arg {
		/// What help calls it.
		name:    &'static str,
		/// Its index among the form's arguments.
		slot:    usize,
		/// The spellings it takes ([`Arg::CHOICES`]).
		choices: &'static [Form],
	},
	/// A word that may be missing, read into a `bool` (`[force]`).
	Flag {
		/// The word.
		word: &'static str,
		/// Its index among the form's arguments.
		slot: usize,
	},
	/// Every remaining token, none or more, read into an argument
	/// (`{name...}`).
	Rest {
		/// What help calls it.
		name:    &'static str,
		/// Its index among the form's arguments.
		slot:    usize,
		/// The spellings it takes ([`Arg::CHOICES`]).
		choices: &'static [Form],
	},
	/// Pieces that may be missing (`[…]`).
	Optional(&'static [Self]),
}

/// Writes `pieces` as help spells them, separated by spaces.
fn spell_pieces(f: &mut fmt::Formatter<'_>, pieces: &[Piece]) -> fmt::Result {
	for (i, piece) in pieces.iter().enumerate() {
		if i > 0 {
			f.write_str(" ")?;
		}
		match piece {
			Piece::Word(word) => f.write_str(word)?,
			Piece::Flag { word, .. } => write!(f, "[{word}]")?,
			Piece::Arg { name, choices: [], .. } => write!(f, "<{name}>")?,
			Piece::Rest { name, choices: [], .. } => write!(f, "<{name}>...")?,
			Piece::Arg { choices, .. } | Piece::Rest { choices, .. } => spell_choices(f, choices)?,
			Piece::Optional(inner) => {
				f.write_str("[")?;
				spell_pieces(f, inner)?;
				f.write_str("]")?;
			},
		}
	}
	Ok(())
}

/// Writes `forms` as alternatives: `left|right|up|down`.
fn spell_choices(f: &mut fmt::Formatter<'_>, forms: &'static [Form]) -> fmt::Result {
	for (i, form) in Form::lines(forms).enumerate() {
		if i > 0 {
			f.write_str("|")?;
		}
		fmt::Display::fmt(form, f)?;
	}
	Ok(())
}

/// What a line no form read was expected to be: `expected A, B or C`,
/// listing the forms whose leading words start it, else those sharing its
/// first word, else every form.
pub fn expected(forms: &'static [Form], tokens: &[Token]) -> String {
	let head = tokens.first().map(|t| t.text.as_str());
	let lines: Vec<&Form> = Form::lines(forms).collect();
	let pick = |keep: &dyn Fn(&Form) -> bool| -> Vec<&Form> {
		lines.iter().copied().filter(|form| keep(form)).collect()
	};
	let mut picked = pick(&|form| form.starts(tokens));
	if picked.is_empty() {
		picked = pick(&|form| head.is_some() && form.head() == head);
	}
	if picked.is_empty() {
		picked = lines;
	}
	let spelled: Vec<String> = picked.iter().map(ToString::to_string).collect();
	match spelled.split_last() {
		None => stencil_i18n::tr!("grammar.expected_nothing").into_owned(),
		Some((last, [])) => stencil_i18n::tr!("grammar.expected_one", last = last),
		Some((last, rest)) => {
			stencil_i18n::tr!("grammar.expected_alternatives", rest = rest.join(", "), last = last,)
		},
	}
}

/// A line being read by a derived grammar's forms in turn (what
/// `#[derive(Grammar)]`'s [`Grammar::claim`] runs).
pub struct Parse<'t> {
	/// The line.
	tokens:  &'t [Token],
	/// Whether a form's leading words started the line, or a form starting
	/// with an argument matched it.
	claimed: bool,
	/// The first argument that failed to read in a form whose leading words
	/// started the line.
	error:   Option<String>,
}

impl<'t> Parse<'t> {
	/// Starts reading `tokens`.
	pub const fn new(tokens: &'t [Token]) -> Self {
		Self { tokens, claimed: false, error: None }
	}

	/// Tries one form: `pieces` against the whole line, `slots` sized to its
	/// arguments, `build` making the command of their tokens ([`Captures`]).
	/// The first command `build` makes, trying optional groups with their
	/// pieces first; `None` when it makes none.
	pub fn line<T>(
		&mut self,
		pieces: &'static [Piece],
		slots: &mut [Slot<'t>],
		mut build: impl FnMut(&Captures<'_, 't>) -> Result<T, String>,
	) -> Option<T> {
		let words = prefix(pieces);
		if !starts(words, self.tokens) {
			return None;
		}
		let tokens = self.tokens;
		let (claimed, error) = (&mut self.claimed, &mut self.error);
		*claimed |= !words.is_empty();
		let flow = bind(&Then { pieces, next: None }, tokens, slots, &mut |slots| {
			*claimed = true;
			match build(&Captures { words, slots }) {
				Ok(command) => ControlFlow::Break(command),
				Err(e) => {
					// An argument of a form the line named; a form starting
					// with an argument takes any word, so its errors say less
					// than the forms' list.
					if !words.is_empty() && error.is_none() {
						*error = Some(e);
					}
					ControlFlow::Continue(())
				},
			}
		});
		flow.break_value()
	}

	/// The answer once no form read the line: the first argument error of a
	/// form whose words started it, else what the forms expect
	/// ([`expected`]); `None` when no form claimed the line.
	pub fn finish<T>(self, forms: &'static [Form]) -> Option<Result<T, String>> {
		if let Some(e) = self.error {
			return Some(Err(e));
		}
		self.claimed.then(|| Err(expected(forms, self.tokens)))
	}
}

/// The tokens one argument of a form matched; `None` for one in a group the
/// line went without.
pub type Slot<'t> = Option<&'t [Token]>;

/// Pieces still to match: the rest of a group, then what follows it.
struct Then<'p> {
	/// The group's pieces left.
	pieces: &'p [Piece],
	/// What follows the group.
	next:   Option<&'p Self>,
}

/// Matches `then` against all of `tokens`, filling `slots`, and calls `done`
/// with every binding that consumes the line (optional groups with their
/// pieces first) until it breaks.
fn bind<'t, B>(
	then: &Then<'_>,
	tokens: &'t [Token],
	slots: &mut [Slot<'t>],
	done: &mut dyn FnMut(&[Slot<'t>]) -> ControlFlow<B>,
) -> ControlFlow<B> {
	let Some((piece, pieces)) = then.pieces.split_first() else {
		return match then.next {
			Some(next) => bind(next, tokens, slots, done),
			None if tokens.is_empty() => done(slots),
			None => ControlFlow::Continue(()),
		};
	};
	let after = Then { pieces, next: then.next };
	match *piece {
		Piece::Word(word) => match tokens.split_first() {
			Some((token, more)) if token.text == word => bind(&after, more, slots, done),
			_ => ControlFlow::Continue(()),
		},
		Piece::Flag { word, slot } => {
			if let Some((token, more)) = tokens.split_first()
				&& token.text == word
			{
				slots[slot] = Some(&tokens[..1]);
				let flow = bind(&after, more, slots, done);
				slots[slot] = None;
				flow?;
			}
			bind(&after, tokens, slots, done)
		},
		Piece::Arg { slot, .. } => {
			let Some((one, more)) = tokens.split_at_checked(1) else {
				return ControlFlow::Continue(());
			};
			slots[slot] = Some(one);
			let flow = bind(&after, more, slots, done);
			slots[slot] = None;
			flow
		},
		Piece::Rest { slot, .. } => {
			slots[slot] = Some(tokens);
			let flow = bind(&after, &[], slots, done);
			slots[slot] = None;
			flow
		},
		Piece::Optional(group) => {
			bind(&Then { pieces: group, next: Some(&after) }, tokens, slots, done)?;
			bind(&after, tokens, slots, done)
		},
	}
}

/// The tokens a form's arguments matched, which `#[derive(Grammar)]` reads
/// into the variant's fields.
pub struct Captures<'c, 't> {
	/// The form's leading words, which errors name.
	words: &'static [Piece],
	/// Each argument's tokens; `None` for one in a group the line went
	/// without.
	slots: &'c [Slot<'t>],
}

impl Captures<'_, '_> {
	/// Argument `slot`, one token ([`Arg::from_word`]), named `name` in
	/// errors.
	pub fn arg<T: Arg>(&self, slot: usize, name: &str) -> Result<T, String> {
		let token = self
			.token(slot)
			.ok_or_else(|| self.error(name, "missing", ""))?;
		self.read(token, name)
	}

	/// Argument `slot` in an optional group: `None` when the line went
	/// without it.
	pub fn opt<T: Arg>(&self, slot: usize, name: &str) -> Result<Option<T>, String> {
		self
			.token(slot)
			.map(|token| self.read(token, name))
			.transpose()
	}

	/// Argument `slot`, every remaining token ([`Arg::from_rest`]).
	pub fn rest<T: Arg>(&self, slot: usize, name: &str) -> Result<T, String> {
		let tokens = self.slots.get(slot).copied().flatten().unwrap_or_default();
		T::from_rest(tokens).map_err(|e| self.error(name, &e, &Spelled(tokens).to_string()))
	}

	/// Whether flag `slot`'s word was there.
	pub fn flag(&self, slot: usize) -> bool {
		self.slots.get(slot).copied().flatten().is_some()
	}

	/// Argument `slot`'s token.
	fn token(&self, slot: usize) -> Option<&Token> {
		self.slots.get(slot).copied().flatten()?.first()
	}

	/// `token` read as argument `name`.
	fn read<T: Arg>(&self, token: &Token, name: &str) -> Result<T, String> {
		T::from_word(token).map_err(|e| self.error(name, &e, &token.text))
	}

	/// Argument `name` failed to read `text`, as `e` says.
	fn error(&self, name: &str, e: &str, text: &str) -> String {
		let mut out = String::new();
		for word in self.words {
			if let Piece::Word(word) = word {
				out.push_str(word);
				out.push(' ');
			}
		}
		stencil_i18n::tr!(
			"grammar.invalid_argument",
			command = out,
			name = name,
			error = e,
			text = format!("{text:?}"),
		)
	}
}

/// Tokens spelled back as a line, each as it was written: bare or quoted.
struct Spelled<'a>(&'a [Token]);

impl fmt::Display for Spelled<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for (i, token) in self.0.iter().enumerate() {
			if i > 0 {
				f.write_str(" ")?;
			}
			if token.quoted {
				quoted(f, &token.text)?;
			} else {
				f.write_str(&token.text)?;
			}
		}
		Ok(())
	}
}

/// A command being spelled by a derived grammar's `Display`: words and
/// arguments separated by spaces.
pub struct Spell<'a, 'f> {
	/// Where it goes.
	f:     &'a mut fmt::Formatter<'f>,
	/// Nothing written yet.
	first: bool,
}

impl<'a, 'f> Spell<'a, 'f> {
	/// Starts spelling into `f`.
	pub const fn new(f: &'a mut fmt::Formatter<'f>) -> Self {
		Self { f, first: true }
	}

	/// Writes a word.
	pub fn word(&mut self, word: &str) -> fmt::Result {
		self.space()?;
		self.f.write_str(word)
	}

	/// Writes a one-token argument: bare when it reads back as one word,
	/// else quoted.
	pub fn arg(&mut self, value: &impl fmt::Display) -> fmt::Result {
		self.space()?;
		word(self.f, &value.to_string())
	}

	/// Writes a `{name...}` argument ([`Arg::spell_rest`]); nothing when that
	/// is empty.
	pub fn rest(&mut self, value: &impl Arg) -> fmt::Result {
		let text = fmt::from_fn(|f| value.spell_rest(f)).to_string();
		if text.is_empty() {
			return Ok(());
		}
		self.space()?;
		self.f.write_str(&text)
	}

	/// Separates what follows from what came before.
	fn space(&mut self) -> fmt::Result {
		if std::mem::replace(&mut self.first, false) {
			Ok(())
		} else {
			self.f.write_str(" ")
		}
	}
}

/// A family of command words and the help `help dev` shows for them (an
/// extension's, [`Extension::commands`](crate::Extension::commands)).
#[derive(Clone, Copy, Debug)]
pub struct CommandSet {
	/// What help and collision errors call it (`control`, `devtools`, the
	/// app's name for its world commands).
	pub name:  &'static str,
	/// Its forms, as help lists them: every word one starts with is the
	/// set's.
	pub forms: &'static [Form],
}

impl CommandSet {
	/// The set `name` of `forms`.
	pub const fn new(name: &'static str, forms: &'static [Form]) -> Self {
		Self { name, forms }
	}

	/// The words its forms start with, each once, in order.
	pub fn heads(&self) -> Vec<&'static str> {
		let mut heads: Vec<&'static str> = Vec::new();
		for head in Form::lines(self.forms).filter_map(Form::head) {
			if !heads.contains(&head) {
				heads.push(head);
			}
		}
		heads
	}
}

/// `^-?(\d+\.?\d*|\.\d+)$` on an unquoted token.
fn is_num(token: Option<&Token>) -> bool {
	let Some(token) = token.filter(|t| !t.quoted) else {
		return false;
	};
	let s = token.text.strip_prefix('-').unwrap_or(&token.text);
	let (int, frac) = match s.split_once('.') {
		Some((int, frac)) => (int, Some(frac)),
		None => (s, None),
	};
	let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
	match frac {
		None => !int.is_empty() && digits(int),
		Some(frac) => digits(int) && digits(frac) && (!int.is_empty() || !frac.is_empty()),
	}
}

/// One command's word and arguments, with accessors producing the harness's
/// error messages.
pub struct Args<'a> {
	/// The command word.
	pub head: &'a str,
	/// Tokens after the command word.
	pub args: &'a [Token],
}

impl<'a> Args<'a> {
	/// A line's first word and the tokens after it; `None` for an empty
	/// line.
	pub fn new(tokens: &'a [Token]) -> Option<Self> {
		let (head, args) = tokens.split_first()?;
		Some(Self { head: &head.text, args })
	}

	/// Argument count.
	pub const fn len(&self) -> usize {
		self.args.len()
	}

	/// Whether there are no arguments.
	pub const fn is_empty(&self) -> bool {
		self.args.is_empty()
	}

	/// Whether argument `i` is an unquoted number.
	pub fn is_num(&self, i: usize) -> bool {
		is_num(self.args.get(i))
	}

	/// Argument `i` as a finite number.
	pub fn num(&self, i: usize, what: &str) -> Result<f64, String> {
		self.number(i, what, f64::is_finite)
	}

	/// Argument `i` as a finite `f32`.
	pub fn num32(&self, i: usize, what: &str) -> Result<f32, String> {
		self.number(i, what, f32::is_finite)
	}

	// A decimal can overflow to infinity even when it fits the grammar.
	// Check it in the precision the command actually uses.
	fn number<T: FromStr + Copy>(
		&self,
		i: usize,
		what: &str,
		finite: fn(T) -> bool,
	) -> Result<T, String> {
		match self.args.get(i) {
			Some(a) if is_num(Some(a)) => {
				a.text.parse().ok().filter(|&n| finite(n)).ok_or_else(|| {
					stencil_i18n::tr!(
						"grammar.bad_number",
						command = self.head,
						text = format!("{:?}", a.text),
					)
				})
			},
			arg => {
				let got = arg.map_or_else(
					|| stencil_i18n::tr!("grammar.nothing",).into_owned(),
					|a| format!("{:?}", a.text),
				);
				Err(stencil_i18n::tr!(
					"grammar.expected_number",
					command = self.head,
					what = what,
					got = got,
				))
			},
		}
	}

	/// Requires exactly `n` arguments.
	pub fn arity(&self, n: usize) -> Result<(), String> {
		if self.args.len() == n {
			Ok(())
		} else {
			Err(stencil_i18n::tr!(
				"grammar.arity",
				command = self.head,
				n = n,
				count = self.args.len(),
			))
		}
	}

	/// A single `on|off` argument.
	pub fn on_off(&self) -> Result<bool, String> {
		self.arity(1)?;
		match self.args[0].text.as_str() {
			"on" => Ok(true),
			"off" => Ok(false),
			v => Err(stencil_i18n::tr!(
				"grammar.expected_switch",
				command = self.head,
				value = format!("{v:?}"),
			)),
		}
	}

	/// Arguments from `from` on, joined by spaces (non-empty).
	pub fn rest(&self, from: usize) -> Result<String, String> {
		let s = self
			.args
			.get(from..)
			.unwrap_or_default()
			.iter()
			.map(|a| a.text.as_str())
			.collect::<Vec<_>>()
			.join(" ");
		let s = s.trim();
		if s.is_empty() {
			return Err(stencil_i18n::tr!("grammar.argument_missing", command = self.head));
		}
		Ok(s.to_owned())
	}

	/// A single argument's text.
	pub fn text(&self) -> Result<String, String> {
		self.arity(1)?;
		Ok(self.args[0].text.clone())
	}

	/// Two numeric arguments starting at `i` as a point.
	pub fn point(&self, i: usize) -> Result<Vec2, String> {
		Ok(Vec2::new(self.num32(i, "x")?, self.num32(i + 1, "y")?))
	}
}

/// The arguments of a line whose first word is `head`, as text: what
/// hand-written grammars read (`None` for another word or an empty line).
pub fn words<'t>(tokens: &'t [Token], head: &str) -> Option<Vec<&'t str>> {
	let (first, args) = tokens.split_first()?;
	(first.text == head).then(|| args.iter().map(|t| t.text.as_str()).collect())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Where a split puts the new pane.
	#[derive(Grammar, Clone, Copy, Debug, PartialEq, Eq)]
	enum Side {
		/// Beside it.
		#[op("right")]
		Right,
		/// Below it.
		#[op("down")]
		Down,
	}

	/// A tab to go to.
	#[derive(Grammar, Debug, PartialEq, Eq)]
	enum Tab {
		/// A new one.
		#[op("new")]
		New,
		/// The `n`th.
		#[op("{n}")]
		Nth(NonZero<usize>),
	}

	/// Commands of their own word, flattened into [`Cmd`].
	#[derive(Grammar, Debug, PartialEq, Eq)]
	enum Plugins {
		/// Runs an action by name.
		#[op("plugins run {action}")]
		Run(String),
	}

	/// One area's commands, sharing their first word with [`Two`]'s.
	#[derive(Grammar, Debug, PartialEq, Eq)]
	enum One {
		/// Sets area one.
		#[op("area one {n}")]
		Set(u8),
	}

	/// The other area's commands.
	#[derive(Grammar, Debug, PartialEq, Eq)]
	enum Two {
		/// Sets area two.
		#[op("area two {n}")]
		Set(u8),
	}

	/// A world of commands.
	#[derive(Grammar, Debug, PartialEq, Eq)]
	enum Cmd {
		/// Splits the pane.
		///
		/// Not help: a second paragraph.
		#[op("split {side}")]
		Split(Side),
		/// Goes to a tab.
		#[op("tab {to}")]
		Tab(Tab),
		/// Sets the opacity.
		#[op("glass {opacity}")]
		Glass(u8),
		/// Sets the font.
		#[op("font-family [{families}]")]
		Font(Option<String>),
		/// Sets a side's font.
		#[op("font-family {side} {families}")]
		SideFont { side: Side, families: String },
		/// Plays a recording.
		#[op("play {file} [from {from}] [until {until}]")]
		Play { file: String, from: Option<u64>, until: Option<u64> },
		/// Goes to a tab the rest of the line names.
		#[op("go {tab...}")]
		Go(Tab),
		/// Quits a process.
		#[op("quit {pid} [force]")]
		Quit { pid: u32, force: bool },
		/// Asks a question.
		#[op("ask {question...}")]
		Ask(String),
		/// Shows or hides the tree.
		#[op("tree {on}")]
		Tree(OnOff),
		/// Opens the inbox.
		#[op("inbox open")]
		#[op("inbox")]
		Inbox,
		/// Plugins.
		#[op(flatten)]
		Plugins(Plugins),
		/// Area one.
		#[op(flatten)]
		One(One),
		/// Area two.
		#[op(flatten)]
		Two(Two),
	}

	fn read(line: &str) -> Result<Cmd, String> {
		line.parse()
	}

	#[test]
	fn decimal_arguments_must_fit_the_requested_precision() {
		let line = format!("point {} {} {}", f32::MAX, "9".repeat(40), "9".repeat(310));
		let tokens = tokenize(&line).unwrap();
		let args = Args::new(&tokens).unwrap();
		assert_eq!(args.num32(0, "x"), Ok(f32::MAX));
		assert!(args.num32(1, "x").is_err());
		assert_eq!(args.num(1, "x"), Ok(1e40));
		assert!(args.num(2, "x").is_err());
	}

	#[test]
	fn commands_spell_back_as_lines_that_read_the_same() {
		for (line, spelled) in [
			("split  down", "split down"),
			("tab 3", "tab 3"),
			("font-family", "font-family"),
			("font-family \"\"", "font-family \"\""),
			("font-family \"A, B\"", "font-family \"A, B\""),
			("font-family down \"#x\"", "font-family down \"#x\""),
			("play \"a b.jsonl\" until 3", "play \"a b.jsonl\" until 3"),
			("play a from 1 until 2", "play a from 1 until 2"),
			("go new", "go new"),
			("quit 3", "quit 3"),
			("quit 3 force", "quit 3 force"),
			("ask what is \"this thing\"", "ask \"what is this thing\""),
			("ask \"two\\nlines\"", "ask \"two\\nlines\""),
			("tree off", "tree off"),
			("inbox", "inbox open"),
			("plugins run \"new tab\"", "plugins run \"new tab\""),
		] {
			let command = read(line).unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(command.to_string(), spelled, "{line}");
			assert_eq!(read(spelled), Ok(command), "{spelled}");
		}
	}

	#[test]
	fn optional_groups_are_tried_with_their_pieces_first_then_without() {
		assert_eq!(read("font-family"), Ok(Cmd::Font(None)));
		// One word is always the families: the second form needs two.
		assert_eq!(read("font-family down"), Ok(Cmd::Font(Some("down".into()))));
		assert_eq!(
			read("font-family down X"),
			Ok(Cmd::SideFont { side: Side::Down, families: "X".into() })
		);
		let play = |from, until| Ok(Cmd::Play { file: "f".into(), from, until });
		assert_eq!(read("play f until 7"), play(None, Some(7)));
		assert_eq!(read("play f from 1"), play(Some(1), None));
		// `until` is a word only where the form has it.
		assert_eq!(
			read("play f until"),
			Err("expected play <file> [from <from>] [until <until>]".into())
		);
	}

	#[test]
	fn errors_name_the_argument_a_named_form_failed_on_else_list_the_forms() {
		assert_eq!(
			read("glass x"),
			Err("glass <opacity>: invalid digit found in string (got \"x\")".into())
		);
		assert_eq!(read("split up"), Err("split <side>: expected right or down (got \"up\")".into()));
		assert_eq!(read("tab 0"), Err("tab <to>: expected new or <n> (got \"0\")".into()));
		assert_eq!(read("go"), Err("go <tab>: expected new or <n> (got \"\")".into()));
		assert_eq!(
			read("font-family a b c"),
			Err("expected font-family [<families>] or font-family right|down <families>".into())
		);
		let tokens = tokenize("frob 1").unwrap_or_default();
		assert!(Cmd::from_tokens(&tokens).is_none(), "an unknown word is another grammar's");
		assert_eq!(Side::from_str("up"), Err("expected right or down".into()));
	}

	#[test]
	fn the_rest_of_a_line_keeps_its_quoting_for_the_grammar_reading_it() {
		assert_eq!(read("go 2"), Ok(Cmd::Go(Tab::Nth(NonZero::new(2).expect("2")))));
		// A quoted word reads as the same text, through the inner grammar.
		assert_eq!(read("go \"new\""), Ok(Cmd::Go(Tab::New)));
		assert!(read("go new 2").is_err());
		// Text takes the words themselves.
		assert_eq!(read("ask a \"b c\""), Ok(Cmd::Ask("a b c".into())));
		assert_eq!(read("ask"), Ok(Cmd::Ask(String::new())));
	}

	#[test]
	fn flattened_grammars_sharing_a_first_word_claim_only_their_own_lines() {
		assert_eq!(read("area two 5"), Ok(Cmd::Two(Two::Set(5))));
		assert_eq!(
			read("area two x"),
			Err("area two <n>: invalid digit found in string (got \"x\")".into())
		);
		assert_eq!(read("area three"), Err("expected area one <n> or area two <n>".into()));
	}

	#[test]
	fn flags_are_words_that_may_be_missing() {
		assert_eq!(read("quit 3 force"), Ok(Cmd::Quit { pid: 3, force: true }));
		assert_eq!(read("quit 3"), Ok(Cmd::Quit { pid: 3, force: false }));
		assert_eq!(read("quit 3 now"), Err("expected quit <pid> [force]".into()));
		assert_eq!(read("tree maybe"), Err("tree <on>: expected on or off (got \"maybe\")".into()));
	}

	#[test]
	fn usage_lists_every_form_with_choices_spelled_out_and_flattened_grammars_inline() {
		let forms: Vec<_> = Cmd::usage().map(|f| (f.to_string(), f.help())).collect();
		let rows: Vec<(&str, &str)> = forms
			.iter()
			.map(|(form, help)| (form.as_str(), help.as_ref()))
			.collect();
		assert_eq!(rows, [
			("split right|down", "Splits the pane."),
			("tab new|<n>", "Goes to a tab."),
			("glass <opacity>", "Sets the opacity."),
			("font-family [<families>]", "Sets the font."),
			("font-family right|down <families>", "Sets a side's font."),
			("play <file> [from <from>] [until <until>]", "Plays a recording."),
			("go new|<n>", "Goes to a tab the rest of the line names."),
			("quit <pid> [force]", "Quits a process."),
			("ask <question>...", "Asks a question."),
			("tree on|off", "Shows or hides the tree."),
			("inbox open", "Opens the inbox."),
			("inbox", "Opens the inbox."),
			("plugins run <action>", "Runs an action by name."),
			("area one <n>", "Sets area one."),
			("area two <n>", "Sets area two."),
		]);
	}
}
