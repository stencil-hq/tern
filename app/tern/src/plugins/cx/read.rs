//! Capped pane, surface and native UI reads on a window context.

use mlua::{Lua, Table, UserDataMethods, Value};
use serde_json::Value as Json;
use tern_plugins::{api::json, catalog::CANVAS};

use super::{SessionCx, app_id, borrow, lua_id, resolve_spec};
use crate::view::{
	Tern,
	read::{self, Caps},
};

/// The pane `pane` names: an id, or a resolve spec (`None` when nothing
/// matches).
pub(super) fn resolve(app: &Tern, pane: Value) -> mlua::Result<Option<u64>> {
	match pane {
		Value::Integer(id) => Ok(Some(app_id(id))),
		Value::Number(id)
			if id.is_finite() && id.fract() == 0.0 && id >= 0.0 && id <= (1u64 << 53) as f64 =>
		{
			Ok(Some(app_id(id as i64)))
		},
		Value::String(spec) => Ok(resolve_spec(&app.session, &spec.to_str()?)),
		_ => Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_cx_read.pane_must_be_an_id_or_resolve").into_owned(),
		)),
	}
}

fn options(opts: Option<Table>) -> mlua::Result<Json> {
	opts.map_or(Ok(Json::Null), |opts| json::to_json(&Value::Table(opts)))
}

fn result(lua: &Lua, mut value: Json, opts: &Json, caps: &Caps) -> mlua::Result<Value> {
	if opts.get("as").and_then(Json::as_str) == Some("text") {
		let kind = value
			.get("kind")
			.and_then(Json::as_str)
			.unwrap_or("surface");
		return lua
			.create_string(read::text(kind, &value, caps.chars))
			.map(Value::String);
	}
	if let Some(info) = value.get_mut("info") {
		for key in ["pane", "tab"] {
			if let Some(id) = info[key].as_u64() {
				info[key] = lua_id(id).into();
			}
		}
	}
	json::from_json(lua, &value)
}

/// Registers window-only read APIs on the scoped session context.
pub(super) fn methods<'a, M: UserDataMethods<SessionCx<'a>>>(methods: &mut M) {
	methods.add_method("pane", |lua, cx, spec: Value| {
		let app = borrow(&cx.app)?;
		let Some(pane) = resolve(&app, spec)?.and_then(|id| app.session.pane(id)) else {
			return Ok(None);
		};
		super::super::window::pane_table(lua, &super::super::PaneInput::of(&app.session, pane))
			.map(Some)
	});
	methods.add_method("read", |lua, cx, (spec, opts): (Value, Option<Table>)| {
		let opts = options(opts)?;
		let caps = Caps::clamp(&opts);
		let app = borrow(&cx.app)?;
		let value = resolve(&app, spec)?.and_then(|id| read::read(&app, id, &caps));
		value.map_or(Ok(Value::Nil), |value| result(lua, value, &opts, &caps))
	});
	methods.add_method("surface", |lua, cx, (spec, opts): (Value, Option<Table>)| {
		let opts = options(opts)?;
		let caps = Caps::clamp(&opts);
		let app = borrow(&cx.app)?;
		let value = resolve(&app, spec)?
			.and_then(|id| read::surface(&app, id, opts.get("root").and_then(Json::as_str), &caps));
		value.map_or(Ok(Value::Nil), |value| result(lua, value, &opts, &caps))
	});
	methods.add_method("view", |lua, cx, (spec, opts): (Value, Option<Table>)| {
		let opts = options(opts)?;
		let caps = Caps::clamp(&opts);
		let mut app = borrow(&cx.app)?;
		let value = resolve(&app, spec)?.and_then(|id| read::view(&mut app, id, &caps));
		value.map_or(Ok(Value::Nil), |value| result(lua, value, &opts, &caps))
	});
	// The user's selected text in a block: pane `spec`'s, else the focused
	// pane's or the first other one's.
	methods.add_method("selection", |lua, cx, (spec, opts): (Value, Option<Table>)| {
		let caps = Caps::clamp(&options(opts)?);
		let app = borrow(&cx.app)?;
		let selected = match spec {
			Value::Nil => read::selected(&app),
			spec => resolve(&app, spec)?.and_then(|id| Some((id, read::selection(&app, id)?))),
		};
		let Some(mut value) =
			selected.and_then(|(id, text)| read::selection_value(&app, id, &text, caps.chars))
		else {
			return Ok(Value::Nil);
		};
		if let Some(id) = value["pane"].as_u64() {
			value["pane"] = lua_id(id).into();
		}
		json::from_json(lua, &value)
	});
	methods.add_method("event", |_, cx, (spec, event): (Value, Table)| {
		let event = json::to_json(&Value::Table(event))?;
		let mut app = borrow(&cx.app)?;
		let id = resolve(&app, spec)?.ok_or_else(|| {
			mlua::Error::runtime(stencil_i18n::tr!("cli.plugins_cx_read.pane_not_found").into_owned())
		})?;
		// A canvas has no program: its actions go to the owner's handlers,
		// as a click's do, once this call has returned.
		if app
			.session
			.pane(id)
			.and_then(|p| p.plugin.as_ref())
			.is_some_and(|p| p.kind == CANVAS)
		{
			if event.get("ev").and_then(Json::as_str) != Some("action")
				|| !event.get("act").is_some_and(Json::is_string)
			{
				return Err(mlua::Error::runtime(
					"a canvas takes only action events ({ev = \"action\", act = …})",
				));
			}
			app.session.queue_canvas_action(id, event);
			return Ok(());
		}
		let term = app
			.session
			.pane_mut(id)
			.and_then(|pane| pane.term.as_mut())
			.ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_read.no_program_runs_in_that_pane").into_owned(),
				)
			})?;
		term.respond(|screen| screen.surface_event(&event));
		Ok(())
	});
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::{super::Caller, *};
	use crate::{session::Session, settings::Settings};

	/// A program that reads nothing.
	struct Quiet;

	impl stencil_term::Link for Quiet {
		fn write(&mut self, _: &[u8]) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	#[test]
	fn selection_reads_the_selected_text_of_a_block_and_nothing_elsewhere() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		let id = app
			.session
			.new_agent(PathBuf::from("/tmp"), String::from("other-agent"), None);
		let mut screen = stencil_term::Screen::new(80, 24);
		screen.feed(b"first line\r\nsecond line");
		screen.select((0, 6), (1, 5));
		let inbox = stencil_term::Inbox::new();
		app.session.pane_mut(id).expect("agent").term =
			Some(stencil_term::Terminal::remote(screen, Quiet, &inbox));
		let lua = mlua::Lua::new();
		super::super::scoped(&lua, &mut app, &Caller::Plugin("test".into()), |cx| {
			lua.globals().set("cx", cx)?;
			lua.globals().set("pane", lua_id(id))?;
			lua.load(
				"
				local sel = cx.session:selection(pane)
				assert(sel.text == 'line\\nsecond', sel.text)
				assert(sel.pane == pane and sel.kind == cx.session:read(pane).kind)
				assert(sel.chars_clipped == nil)
				-- Without a pane: the block holding one.
				assert(cx.session:selection().text == sel.text)
				local short = cx.session:selection(pane, {max_chars = 3})
				assert(short.text == 'lin' and short.chars_clipped)
				assert(cx.session:selection(pane + 1000) == nil)
			",
			)
			.exec()
		})
		.expect("selection reads");
		app.session
			.pane_mut(id)
			.and_then(|p| p.term.as_mut())
			.expect("terminal")
			.screen_mut()
			.clear_selection();
		let lua = mlua::Lua::new();
		super::super::scoped(&lua, &mut app, &Caller::Plugin("test".into()), |cx| {
			lua.globals().set("cx", cx)?;
			lua.load("assert(cx.session:selection() == nil)").exec()
		})
		.expect("nothing selected");
	}
}
