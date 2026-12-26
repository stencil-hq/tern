//! Safe, non-executing reader for the small `.vimrc` subset Tern understands.

/// Reads the last active `set clipboard=...` directive from a `.vimrc`.
///
/// Tern only recognizes the `unnamed` and `unnamedplus` clipboard flags and
/// simple `if has('feature') || ...` conditions. It ignores all other Vimscript
/// rather than executing commands or shell providers from a user's config.
#[must_use]
pub fn parse_vimrc_clipboard(text: &str, windows: bool) -> Option<bool> {
	#[derive(Clone, Copy)]
	struct Condition {
		matches: Option<bool>,
		in_else: bool,
	}

	let mut conditions = Vec::<Condition>::new();
	let mut clipboard = None;

	for raw in text.lines() {
		let line = raw.trim();
		if line.is_empty() || line.starts_with('"') {
			continue;
		}

		if let Some(expr) = line.strip_prefix("if ") {
			conditions.push(Condition { matches: platform_condition(expr, windows), in_else: false });
			continue;
		}
		if line == "else" {
			if let Some(condition) = conditions.last_mut() {
				condition.in_else = true;
			}
			continue;
		}
		if line == "endif" {
			conditions.pop();
			continue;
		}

		let active = conditions.iter().all(|condition| {
			condition
				.matches
				.is_some_and(|matches| matches != condition.in_else)
		});
		if !active {
			continue;
		}

		let command = line
			.split_once('"')
			.map_or(line, |(command, _)| command)
			.trim();
		let Some(options) = command
			.strip_prefix("set ")
			.or_else(|| command.strip_prefix("set\t"))
		else {
			continue;
		};

		for option in options.split_whitespace() {
			let Some(value) = option.strip_prefix("clipboard=") else {
				continue;
			};
			clipboard = Some(
				value
					.split(',')
					.any(|flag| matches!(flag, "unnamed" | "unnamedplus")),
			);
		}
	}

	clipboard
}

fn platform_condition(expr: &str, windows: bool) -> Option<bool> {
	let mut matched = false;
	for term in expr.split("||") {
		let term = term.trim();
		let (negated, term) = term
			.strip_prefix('!')
			.map_or((false, term), |term| (true, term.trim()));
		let feature = term.strip_prefix("has('")?.strip_suffix("')")?;
		let feature_matches = match feature {
			"win32" | "win64" | "win32unix" => windows,
			"unix" => !windows,
			_ => return None,
		};
		matched |= feature_matches != negated;
	}
	Some(matched)
}

#[cfg(test)]
mod tests {
	use super::parse_vimrc_clipboard;

	#[test]
	fn recognizes_a_direct_clipboard_setting() {
		assert_eq!(parse_vimrc_clipboard("set clipboard=unnamedplus", false), Some(true));
		assert_eq!(parse_vimrc_clipboard("set clipboard=", false), Some(false));
		assert_eq!(parse_vimrc_clipboard("set number", false), None);
	}

	#[test]
	fn respects_supported_platform_conditionals_and_ignores_other_vimscript() {
		let vimrc = r#"if has('win32unix') || has('win32') || has('win64')
    set clipboard=unnamed
else
    set clipboard=unnamedplus
endif
if executable('win32yank.exe')
    let g:clipboard = {'copy': 'arbitrary command'}
endif
"#;
		assert_eq!(parse_vimrc_clipboard(vimrc, true), Some(true));
		assert_eq!(parse_vimrc_clipboard(vimrc, false), Some(true));
		assert_eq!(parse_vimrc_clipboard("let g:clipboard = {}", true), None);
		assert_eq!(
			parse_vimrc_clipboard(
				"if executable('provider')\nset clipboard=\nelse\nset clipboard=unnamedplus\nendif",
				true
			),
			None
		);
	}
}
