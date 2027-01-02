//! What host-context Lua asks the windows of a pane to do (`Reply::Effects`,
//! a JSON array of [`Effect`]s).

use serde::{Deserialize, Serialize};

/// One request from host Lua to windows: `{"toast":{"level","text","sub"}}`,
/// `{"open":"target"}`, `{"copy":"text"}` or `{"wake":"plugin"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
	/// Show a toast.
	Toast {
		/// `info`, `success`, `warn` or `error`.
		level: String,
		/// The headline.
		text:  String,
		/// The second line.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		sub:   Option<String>,
	},
	/// Open a path or URL through the window's routing.
	Open(String),
	/// Put text on the clipboard.
	Copy(String),
	/// Wake this plugin's window half on the host's machine only.
	Wake(String),
	/// Change one of the window's own settings a plugin UI may change
	/// ([`crate::replica::cap::SETTINGS`], `settings.write`, under a gesture
	/// in that window): sent by the daemon running a browser's VM to that
	/// browser alone, whose settings they are. `value` is JSON.
	Setting {
		/// The key.
		key:   String,
		/// Its new value (JSON).
		value: String,
	},
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wire_shape() {
		let effects = vec![
			Effect::Toast { level: "info".into(), text: "hi".into(), sub: Some("there".into()) },
			Effect::Open("/tmp/x".into()),
			Effect::Copy("text".into()),
		];
		let json = serde_json::to_string(&effects).unwrap();
		assert_eq!(
			json,
			r#"[{"toast":{"level":"info","text":"hi","sub":"there"}},{"open":"/tmp/x"},{"copy":"text"}]"#
		);
		assert_eq!(serde_json::from_str::<Vec<Effect>>(&json).unwrap(), effects);
		let bare: Effect = serde_json::from_str(r#"{"toast":{"level":"warn","text":"t"}}"#).unwrap();
		assert_eq!(bare, Effect::Toast { level: "warn".into(), text: "t".into(), sub: None });
	}
}
