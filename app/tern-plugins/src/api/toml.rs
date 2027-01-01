//! Read TOML documents from either half of a plugin.

use mlua::{Lua, LuaSerdeExt, LuaString, Table, Value};
use toml::Value as Toml;

pub(super) fn install(lua: &Lua, tern: &Table) -> mlua::Result<()> {
	let module = lua.create_table()?;
	module.set(
		"decode",
		lua.create_function(|lua, text: LuaString| {
			let bad_input =
				|error: String| mlua::Error::runtime(stencil_i18n::tr!("toml.decode", error = error));
			let text = text.to_str().map_err(|e| bad_input(e.to_string()))?;
			let doc: toml::Table = toml::from_str(&text).map_err(|e| bad_input(e.to_string()))?;
			value(lua, &Toml::Table(doc))
		})?,
	)?;
	tern.set("toml", module)
}

fn value(lua: &Lua, item: &Toml) -> mlua::Result<Value> {
	Ok(match item {
		Toml::String(s) => Value::String(lua.create_string(s)?),
		Toml::Integer(i) => Value::Integer(*i),
		Toml::Float(f) => Value::Number(*f),
		Toml::Boolean(b) => Value::Boolean(*b),
		Toml::Datetime(d) => Value::String(lua.create_string(d.to_string())?),
		Toml::Array(items) => {
			let t = lua.create_table_with_capacity(items.len(), 0)?;
			for item in items {
				t.raw_push(value(lua, item)?)?;
			}
			t.set_metatable(Some(lua.array_metatable()))?;
			Value::Table(t)
		},
		Toml::Table(fields) => {
			let t = lua.create_table_with_capacity(0, fields.len())?;
			for (name, item) in fields {
				t.raw_set(name.as_str(), value(lua, item)?)?;
			}
			Value::Table(t)
		},
	})
}
