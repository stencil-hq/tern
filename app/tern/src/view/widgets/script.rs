//! World commands for the widget bar (see `world`): place widgets, open
//! and close the editor, and lay out fixed data for the meters, usage and
//! clock so scenarios shoot the same pixels every run.

use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_window::grammar::{Grammar, OnOff};

use super::{Tern, done, edit, editing};
use crate::widgets::{Kind, Look, Placed, Style, StyleDef};

/// Settle after a command (ms): the gallery's rise and the bar's FLIP.
const SETTLED_MS: f64 = 450.0;

/// A widget bar world command.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Places the widgets the status line showed: directory, branch, last
	/// command, then (at the far end) scrollback, grid size and plugin
	/// segments.
	#[op("widgets classic")]
	Classic,
	/// Places these widgets, in order (`ID` or `ID@STYLE`: `cpu@ring`,
	/// `usage:anthropic`, `hello/greeting@bar`); none empties the bar.
	#[op("widgets set {ids...}")]
	Set(String),
	/// Opens or closes the editor (bare: opens it).
	#[op("widgets edit [{on}]")]
	Edit(Option<OnOff>),
	/// Stops the meters', usage and clock feeds and lays out fixed data
	/// held against a silent omp report.
	#[op("widgets fixture held")]
	FixtureHeld,
	/// Stops the meters', usage and clock feeds and lays out fixed data.
	#[op("widgets fixture")]
	Fixture,
	/// Sets how the bar sets its widgets apart.
	#[op("widgets look {look}")]
	Look(Look),
	/// Pins the card of the bar's first widget `ID` (`cpu`,
	/// `usage:anthropic`), as a click on it does, settling once what it
	/// reads in the background arrived; bare: hides the card.
	#[op("widgets card [{id}]")]
	Card(Option<String>),
}

impl Script {
	/// Runs it.
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		match self {
			Self::Classic => app.session.set_widgets(crate::widgets::classic()),
			Self::Set(ids) => {
				let list = parse(ids).map_err(CommandError::Failed)?;
				app.session.set_widgets(list);
			},
			Self::Edit(on) => {
				if on.is_none_or(|on| on.on()) {
					edit(app);
				} else {
					done(app);
				}
			},
			Self::FixtureHeld => {
				app.widgets.feeds.fixture_held(stencil_time::clock::now());
			},
			Self::Fixture => {
				app.widgets.feeds.fixture(stencil_time::clock::now());
			},
			Self::Look(look) => app.session.set_widget_look(*look),
			Self::Card(None) => super::cards::close(app),
			Self::Card(Some(id)) => {
				if !super::cards::open(app, id) {
					return Err(CommandError::Failed(tr!(
						"widgets.script.widget_has_no_card",
						id = format!("{id:?}"),
					)));
				}
				app.render();
				return Ok(Settle::Until { done: |app| !super::cards::busy(app), then: SETTLED_MS });
			},
		}
		app.render();
		Ok(Settle::After(SETTLED_MS))
	}
}

/// The widgets `ids` names (`ID` or `ID@STYLE`, by spaces): a style of
/// Tern's widget it offers, or of a plugin's a generic one.
fn parse(ids: &str) -> Result<Vec<Placed>, String> {
	ids.split_whitespace()
		.map(|word| {
			let (id, style) = word
				.split_once('@')
				.map_or((word, None), |(id, s)| (id, Some(s)));
			let Some(kind) = Kind::of(id) else {
				return Err(tr!("widgets.script.unknown_widget", id = format!("{id:?}")));
			};
			let offered: Vec<StyleDef> = match kind {
				Kind::Plugin { .. } => Style::ALL.iter().map(|s| s.def()).collect(),
				kind => super::skins::styles(kind).to_vec(),
			};
			if let Some(style) = style
				&& !offered.iter().any(|s| s.word == style)
			{
				let words: Vec<&str> = offered.iter().map(|s| s.word).collect();
				return Err(tr!(
					"widgets.script.unknown_style",
					id = id,
					style = format!("{style:?}"),
					styles = words.join(", "),
				));
			}
			Ok(Placed { id: id.to_owned(), style: style.map(str::to_owned) })
		})
		.collect()
}

/// The bar as `state` reports it: its widgets (`ID` or `ID@STYLE`), whether
/// it shows, whether the editor is open, and the widget whose card shows.
pub fn state(app: &Tern) -> serde_json::Value {
	let ids: Vec<String> = app
		.session
		.settings
		.widgets
		.iter()
		.map(|w| match &w.style {
			Some(style) => format!("{}@{style}", w.id),
			None => w.id.clone(),
		})
		.collect();
	let html = app.ui.root();
	serde_json::json!({
		"ids": ids,
		"shown": app.ui.has_class(html, "tn-widgets"),
		"editing": editing(app),
		"card": super::cards::shown(app),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ids_carry_their_style_after_an_at() {
		assert_eq!(parse("cpu@ring usage:anthropic").expect("parse"), [
			Placed { id: String::from("cpu"), style: Some(String::from("ring")) },
			Placed::new("usage:anthropic"),
		]);
		assert!(parse("").expect("none").is_empty());
		assert!(parse("cpu@sideways").is_err());
		assert!(parse("bogus").is_err());
	}
}
