//! Preferences for installed language servers (Settings › Files & Editor ›
//! Language Servers).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use stencil_lsp::{LspConfig, ServerOverride};
use stencil_settings::settings;

/// The longest idle timeout Settings and `settings.json` keep, in seconds.
pub const MAX_IDLE_TIMEOUT_SECS: u32 = 60 * 60;

/// Non-empty entries of [`LspSettings::custom_commands`], trimmed.
fn custom_entries(commands: &str) -> impl Iterator<Item = &str> {
	commands
		.split([';', '\n'])
		.map(str::trim)
		.filter(|entry| !entry.is_empty())
}

/// Removes `language`'s custom command entries from `commands`, keeping the
/// remaining entries and separators as written; `None` when nothing matched.
fn remove_custom_language(commands: &str, language: &str) -> Option<String> {
	let mut changed = false;
	let mut started = false;
	let mut pending_space = "";
	let mut kept = String::with_capacity(commands.len());
	for part in commands.split_inclusive([';', '\n']) {
		let sep_len = part
			.chars()
			.next_back()
			.filter(|ch| *ch == ';' || *ch == '\n')
			.map_or(0, char::len_utf8);
		let body = &part[..part.len() - sep_len];
		let leading_len = body.len() - body.trim_start().len();
		let leading = &body[..leading_len];
		let matches = body
			.trim()
			.split_once('=')
			.is_some_and(|(lang, _)| lang.trim() == language);
		if matches {
			changed = true;
			if started && pending_space.is_empty() {
				pending_space = leading;
			}
			continue;
		}
		if started {
			if leading.is_empty() {
				kept.push_str(pending_space);
			} else {
				kept.push_str(leading);
			}
			kept.push_str(&body[leading_len..]);
			kept.push_str(&part[body.len()..]);
		} else {
			kept.push_str(part.trim_start());
			started = true;
		}
		pending_space = "";
	}
	changed.then(|| {
		kept
			.trim_end_matches(|ch: char| ch == ';' || ch.is_whitespace())
			.to_owned()
	})
}

/// Language Server Protocol (LSP) preferences.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspSettings {
	/// Start installed language servers on the file's host when a supported file
	/// opens.
	pub enabled:         bool = true,
	/// Show inline type and parameter inlay hints when LSP is enabled.
	pub inlay_hints:     bool = true,
	/// Color code with the server's semantic tokens (types, calls, fields,
	/// constants) over the grammar's highlighting when LSP is enabled.
	pub semantic_tokens: bool = true,
	/// Show hover documentation popovers when LSP is enabled.
	pub hover:           bool = true,
	/// Show LSP autocomplete popups when LSP is enabled.
	pub completion:      bool = true,
	/// Show LSP diagnostics (squiggles, gutter dots, scrollbar ticks) when LSP
	/// is enabled.
	pub diagnostics:     bool = true,
	/// Show signature help while typing function call arguments when LSP is
	/// enabled.
	pub signature_help:  bool = true,
	/// Seconds to keep a language server running after its last file or plugin
	/// query closes (0 stops it immediately).
	pub idle_timeout_secs: u32 = 60,
	/// Quick custom server command overrides editable in Settings
	/// (semicolon-separated `lang=command [args...]`, e.g. `rust=rust-analyzer;
	/// python=basedpyright-langserver --stdio`).
	pub custom_commands: String,
	/// Structured per-language / per-server overrides in `settings.json`.
	pub servers:         BTreeMap<String, ServerOverride>,
	/// Preferred built-in server name per language, set from the file's
	/// language popup.
	pub preferred:       BTreeMap<String, String>,
}

impl LspSettings {
	/// Keeps the idle timeout at most [`MAX_IDLE_TIMEOUT_SECS`].
	pub fn clamp(&mut self) {
		self.idle_timeout_secs = self.idle_timeout_secs.min(MAX_IDLE_TIMEOUT_SECS);
		self
			.preferred
			.retain(|lang, server| !lang.trim().is_empty() && !server.trim().is_empty());
	}

	/// Selects built-in server `server` for `language`, removing any
	/// language-level custom command that would shadow it.
	pub fn choose_builtin(&mut self, language: &str, server: &str) {
		self
			.preferred
			.insert(language.to_owned(), server.to_owned());
		if let Some(commands) = remove_custom_language(&self.custom_commands, language) {
			self.custom_commands = commands;
		}
		if let Some(over) = self.servers.get_mut(language) {
			if over.command.take().is_some() {
				over.args = None;
			}
			over.disabled = false;
		}
		if self.servers.get(language).is_some_and(|over| {
			over.command.is_none()
				&& over.args.is_none()
				&& !over.disabled
				&& over.initialization_options.is_none()
		}) {
			self.servers.remove(language);
		}
		if let Some(over) = self.servers.get_mut(server) {
			over.disabled = false;
		}
	}

	/// Converts user preferences into the wire [`LspConfig`] sent to file hubs.
	#[must_use]
	pub fn to_lsp_config(&self) -> LspConfig {
		let mut servers = self.servers.clone();
		for entry in custom_entries(&self.custom_commands) {
			let Some((lang, rhs)) = entry.split_once('=') else {
				continue;
			};
			let lang = lang.trim();
			let mut parts = rhs.split_whitespace();
			let Some(cmd) = parts.next() else {
				continue;
			};
			if lang.is_empty() {
				continue;
			}
			let args: Vec<String> = parts.map(str::to_owned).collect();
			let server = servers.entry(lang.to_owned()).or_default();
			server.command = Some(cmd.to_owned());
			server.args = Some(args);
		}
		LspConfig {
			enabled: self.enabled,
			inlay_hints: self.inlay_hints,
			hover: self.hover,
			completion: self.completion,
			diagnostics: self.diagnostics,
			signature_help: self.signature_help,
			idle_timeout_secs: u64::from(self.idle_timeout_secs),
			servers,
			preferred: self.preferred.clone(),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn missing_preferences_enable_installed_servers_but_an_explicit_opt_out_survives() {
		let missing: LspSettings = serde_json::from_str("{}").unwrap();
		let off: LspSettings = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
		assert!(missing.to_lsp_config().enabled);
		assert!(!off.to_lsp_config().enabled);
	}

	#[test]
	fn preferred_language_server_is_sent_to_hosts() {
		let mut settings = LspSettings::default();
		settings
			.preferred
			.insert(String::from("python"), String::from("ty"));
		assert_eq!(
			settings
				.to_lsp_config()
				.preferred
				.get("python")
				.map(String::as_str),
			Some("ty")
		);
		settings
			.preferred
			.insert(String::from(" "), String::from("ty"));
		settings
			.preferred
			.insert(String::from("python"), String::new());
		settings.clamp();
		assert!(settings.preferred.is_empty());
	}

	#[test]
	fn language_commands_override_server_launch() {
		let custom = LspSettings {
			servers: BTreeMap::from([(String::from("rust"), ServerOverride {
				disabled: true,
				initialization_options: Some(serde_json::json!({"checkOnSave": false})),
				..ServerOverride::default()
			})]),
			custom_commands: String::from(
				"rust=/usr/local/bin/ra; python=pylsp --check-parent-process",
			),
			..LspSettings::default()
		};
		let cfg = custom.to_lsp_config();
		assert!(cfg.enabled);
		assert_eq!(cfg.servers["rust"].command.as_deref(), Some("/usr/local/bin/ra"));
		assert!(cfg.servers["rust"].args.as_ref().is_some_and(Vec::is_empty));
		assert!(cfg.servers["rust"].disabled);
		assert_eq!(
			cfg.servers["rust"].initialization_options,
			custom.servers["rust"].initialization_options
		);
		assert_eq!(cfg.servers["python"].command.as_deref(), Some("pylsp"));
		assert_eq!(cfg.servers["python"].args, Some(vec![String::from("--check-parent-process")]));
	}

	#[test]
	fn choosing_a_builtin_server_clears_language_custom_commands() {
		let mut settings = LspSettings {
			custom_commands: String::from(
				"rust=rust-analyzer; python=pylsp --check-parent-process\ngo=gopls",
			),
			servers: BTreeMap::from([
				(String::from("python"), ServerOverride {
					command:                Some(String::from("/old/python-ls")),
					args:                   Some(vec![String::from("--stdio")]),
					initialization_options: Some(serde_json::json!({"mode": "workspace"})),
					disabled:               true,
				}),
				(String::from("ty"), ServerOverride { disabled: true, ..ServerOverride::default() }),
			]),
			..LspSettings::default()
		};
		settings.choose_builtin("python", "ty");
		assert_eq!(settings.preferred.get("python").map(String::as_str), Some("ty"));
		assert_eq!(settings.custom_commands, "rust=rust-analyzer; go=gopls");
		assert!(!settings.servers["ty"].disabled);
		let python = &settings.servers["python"];
		assert!(python.command.is_none());
		assert!(python.args.is_none());
		assert!(!python.disabled);
		assert_eq!(python.initialization_options, Some(serde_json::json!({"mode": "workspace"})));
		let cfg = settings.to_lsp_config();
		assert!(cfg.servers["python"].command.is_none());
		assert!(cfg.servers["python"].args.is_none());
		assert_eq!(cfg.preferred.get("python").map(String::as_str), Some("ty"));

		settings
			.servers
			.insert(String::from("python"), ServerOverride {
				command: Some(String::from("/old/python-ls")),
				..ServerOverride::default()
			});
		settings.choose_builtin("python", "ty");
		assert!(!settings.servers.contains_key("python"));
	}

	#[test]
	fn choosing_a_builtin_server_keeps_unrelated_command_text() {
		let mut settings = LspSettings {
			custom_commands: String::from("rust=rust-analyzer\npython=pylsp\ngo=gopls"),
			..LspSettings::default()
		};
		settings.choose_builtin("lua", "lua-ls");
		assert_eq!(settings.custom_commands, "rust=rust-analyzer\npython=pylsp\ngo=gopls");
		settings.choose_builtin("python", "ty");
		assert_eq!(settings.custom_commands, "rust=rust-analyzer\ngo=gopls");
	}
}
