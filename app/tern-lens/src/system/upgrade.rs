//! Homebrew prints the plan in package order, then repaints concurrent
//! downloads in completion order. Join the two without reordering the rows.

use std::collections::BTreeMap;

use super::{Align, Cell, Col, MAX_ROWS, Node, NodeExt, build, capped, parse, span};

#[derive(Default)]
struct Package<'a> {
	name:     &'a str,
	from:     &'a str,
	to:       &'a str,
	size:     &'a str,
	transfer: Option<Transfer<'a>>,
	receipt:  Option<&'a str>,
	/// Which plan heading this row was last listed under. A second
	/// occurrence under the same heading is a distinct package, even
	/// if both versions are identical.
	plan:     usize,
	/// Plans omit the kind. Transfers and receipts disambiguate a
	/// formula and a cask that share a token.
	cask:     Option<bool>,
	other:    Option<usize>,
}

#[derive(Default)]
struct Packages<'a> {
	index: BTreeMap<&'a str, usize>,
	rows:  Vec<Package<'a>>,
}

// A plan or download heading may qualify a token with its tap. Cellar
// paths and most transfers do not. Each token can have a formula and a
// cask, even if they come from different taps.
fn token(name: &str) -> &str {
	name.rsplit_once('/').map_or(name, |(_, short)| short)
}

fn versioned_alias<'a>(name: &'a str, version: &str) -> Option<&'a str> {
	let (base, suffix) = name.rsplit_once('@')?;
	let rest = version.strip_prefix(suffix)?;
	(suffix.starts_with(|c: char| c.is_ascii_digit())
		&& (rest.is_empty() || rest.starts_with(['.', '_'])))
	.then_some(base)
}

impl<'a> Packages<'a> {
	fn choose(&self, first: usize, other: usize, cask: bool, name: &str, version: &str) -> usize {
		let row = &self.rows[first];
		let alt = &self.rows[other];
		// Match a known kind first. The plan lists formulae before
		// casks, but the cask download can finish first.
		let use_other = if let Some(kind) = row.cask {
			kind != cask
		} else if let Some(kind) = alt.cask {
			kind == cask
		} else if name.contains('/') && (row.name == name) != (alt.name == name) {
			alt.name == name
		} else if !version.is_empty() && (row.to == version) != (alt.to == version) {
			alt.to == version
		} else {
			cask
		};
		if use_other { other } else { first }
	}

	/// A versioned formula may be requested by its unversioned alias.
	/// Require both the name and the planned version to agree; a
	/// dependency with a similar name is not evidence of an alias.
	fn key(&self, name: &'a str) -> &'a str {
		let key = token(name);
		if let Some((base, _)) = key.rsplit_once('@')
			&& !self.index.contains_key(key)
			&& let Some(&i) = self.index.get(base)
			&& versioned_alias(key, self.rows[i].to).is_some()
		{
			base
		} else {
			key
		}
	}

	/// Without a plan the canonical name can precede the alias. Prefer
	/// an exact name, then a unique versioned match. For a shared token
	/// an individual upgrade can also be identified by the old version
	/// or by the fact that the other install already finished.
	fn transition(&self, p: &Package<'a>) -> Option<usize> {
		let key = self.key(p.name);
		let Some(&i) = self.index.get(key) else {
			let mut matches = self
				.index
				.range(key..)
				.take_while(|(name, _)| name.starts_with(key))
				.filter(|(name, _)| versioned_alias(name, p.to) == Some(key));
			let (_, &i) = matches.next()?;
			return matches.next().is_none().then_some(i);
		};
		let row = &self.rows[i];
		let Some(other) = row.other else {
			return Some(i);
		};
		let alt = &self.rows[other];
		let second = if !p.from.is_empty() && (row.from == p.from) != (alt.from == p.from) {
			alt.from == p.from
		} else if (row.to == p.to) != (alt.to == p.to) {
			alt.to == p.to
		} else if row.receipt.is_some() != alt.receipt.is_some() {
			row.receipt.is_some()
		} else if row.from.is_empty() != alt.from.is_empty() {
			alt.from.is_empty()
		} else {
			row.cask == Some(true) || alt.cask == Some(false)
		};
		Some(if second { other } else { i })
	}

	/// The progress formatter truncates the description before the
	/// phase and byte columns. Only expand a unique, non-exact prefix.
	fn transfer_name(
		&self,
		name: &'a str,
		version: &str,
		transfer: &Transfer<'_>,
	) -> Option<&'a str> {
		if version.is_empty() && !transfer.size.is_empty() && !self.index.contains_key(name) {
			let mut candidates = self
				.index
				.range(name..)
				.take_while(|(key, _)| key.starts_with(name));
			if let Some((_, &i)) = candidates.next() {
				return candidates.next().is_none().then_some(self.rows[i].name);
			}
		}
		Some(name)
	}

	fn package(
		&mut self,
		name: &'a str,
		version: &str,
		cask: Option<bool>,
		plan: usize,
	) -> &mut Package<'a> {
		let key = if plan == 0 {
			self.key(name)
		} else {
			token(name)
		};
		let i = if let Some(first) = self.index.get(key).copied() {
			let row = &self.rows[first];
			if let Some(other) = row.other {
				match cask {
					Some(kind) => self.choose(first, other, kind, name, version),
					None if plan != 0 && row.plan == plan => other,
					None => first,
				}
			} else if (cask.is_some() && row.cask.is_some() && cask != row.cask)
				|| (cask.is_none() && plan != 0 && row.plan == plan)
			{
				let other = self.rows.len();
				self.rows[first].other = Some(other);
				self
					.rows
					.push(Package { name, cask, other: Some(first), ..Package::default() });
				other
			} else {
				first
			}
		} else {
			let i = self.rows.len();
			self.index.insert(key, i);
			self.rows.push(Package { name, ..Package::default() });
			i
		};
		let row = &mut self.rows[i];
		if name.contains('/') && !row.name.contains('/') {
			row.name = name;
		}
		row.cask = row.cask.or(cask);
		row
	}

	fn table(&self, live: bool) -> Node {
		let has_status = self
			.rows
			.iter()
			.any(|p| p.receipt.is_some() || p.transfer.is_some());
		let mut cols =
			vec![Col { priority: 4, ..Col::new("name", stencil_i18n::tr!("py_go.package")) }, Col {
				priority: if has_status { 1 } else { 3 },
				..Col::new("version", stencil_i18n::tr!("system.version"))
			}];
		if has_status {
			cols.push(Col {
				priority: 3,
				grow: 1.0,
				..Col::new("status", stencil_i18n::tr!("py_go.status"))
			});
		}
		cols.push(Col {
			priority: 2,
			align: Align::End,
			..Col::new("size", stencil_i18n::tr!("files.size"))
		});
		let rows = self
			.rows
			.iter()
			.take(MAX_ROWS)
			.map(|p| {
				let mut version = Vec::new();
				if !p.from.is_empty() {
					version.push(span(format!("{} → ", p.from), "muted"));
				}
				version.push(span(p.to, ""));
				let mut cells = Vec::with_capacity(cols.len());
				let mut name = vec![span(p.name, "strong")];
				if p.other.is_some()
					&& let Some(t) = &p.transfer
				{
					name.push(span(format!(" ({})", t.kind), "muted"));
				}
				cells.push(Cell::from(name));
				cells.push(version.into());
				if has_status {
					let state = if let Some(receipt) = p.receipt {
						let label = stencil_i18n::tr!("system.installed");
						let installed = if p.cask == Some(false) {
							let mut link = build::path(receipt, None);
							link["t"] = label.into();
							link
						} else {
							span(label, "success")
						};
						vec![installed].into()
					} else if let Some(t) = &p.transfer {
						t.cell(live)
					} else {
						Vec::new().into()
					};
					cells.push(state);
				}
				let size = p
					.transfer
					.as_ref()
					.map(|t| t.size)
					.filter(|s| !s.is_empty())
					.unwrap_or(p.size);
				cells.push(vec![span(size, "num")].into());
				cells
			})
			.collect();
		capped(build::table(cols, rows), self.rows.len())
	}
}

struct Transfer<'a> {
	line:     &'a str,
	kind:     &'a str,
	state:    &'a str,
	size:     &'a str,
	fraction: Option<f64>,
}

impl Transfer<'_> {
	fn complete(&self) -> bool {
		matches!(self.state, "Downloaded" | "Verified" | "Already downloaded")
	}

	fn cell(&self, live: bool) -> Cell {
		if live && let Some(value) = self.fraction {
			return build::meter_cell(value, None);
		}
		if !live && matches!(self.state, "Downloading" | "Verifying" | "Extracting") {
			return Vec::new().into();
		}
		let style = if self.complete() {
			"success"
		} else if self.state == "Failed" {
			"error"
		} else {
			"muted"
		};
		vec![span(self.state, style)].into()
	}
}

/// A spinner or checkmark, kind, name, optional version, optional hash bar,
/// then status and byte counts. The padding may be on either side of `/`.
fn transfer(line: &str) -> Option<(&str, &str, bool, Transfer<'_>)> {
	let original = line;
	let rejected = line.starts_with(['✘', '✗']);
	let fulfilled = line.starts_with(['✔', '✓']);
	let line = line
		.trim_start_matches(|c: char| {
			matches!(c, '✔' | '✓' | '✘' | '✗' | '\u{fe0e}' | '\u{fe0f}' | '\u{2800}'..='\u{28ff}')
		})
		.trim_start();
	let (kind, rest) = line.split_once(' ')?;
	if !matches!(kind, "Bottle" | "Cask" | "Formula") {
		return None;
	}
	let manifest = rest.strip_prefix("Manifest ");
	let rest = manifest.unwrap_or(rest).trim_start();
	let (name, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
	// On narrow terminals only part of "Manifest" can fit before
	// the phase. Do not use that fragment as a package name.
	if name.is_empty() || (kind == "Bottle" && manifest.is_none() && "Manifest".starts_with(name)) {
		return None;
	}
	let rest = rest.trim_start();
	let (version, rest) = if let Some(v) = rest.strip_prefix('(') {
		if let Some(pair) = v.split_once(')') {
			pair
		} else {
			// A clipped description can still have a complete phase and
			// byte counts. Never treat the partial version as a target.
			(
				"",
				v.split_once(char::is_whitespace)
					.map_or("", |(_, tail)| tail),
			)
		}
	} else {
		("", rest)
	};
	let rest = rest.trim_start_matches([' ', '#', '\t']);
	// The leading mark is the queue result. The phase can still say
	// "Downloading" on rejection, or be absent when there is no size.
	let phase = [
		"Downloading",
		"Downloaded",
		"Already downloaded",
		"Verified",
		"Verifying",
		"Extracting",
		"Failed",
	]
	.into_iter()
	.find(|s| rest.starts_with(s));
	let state = if rejected {
		"Failed"
	} else if let Some(phase) = phase {
		phase
	} else if fulfilled && rest.is_empty() {
		if manifest.is_some() {
			"Verified"
		} else {
			"Downloaded"
		}
	} else {
		return None;
	};
	let counts = phase.map_or("", |phase| rest[phase.len()..].trim());
	let mut size = counts;
	let mut fraction = None;
	if let Some((have, total)) = counts.split_once('/') {
		if state == "Downloading" {
			if let (Some(n), Some(d)) = (parse::size(have), parse::size(total))
				&& d > 0
			{
				fraction = Some(n as f64 / d as f64);
			}
		} else if have.trim() == total.trim() {
			size = total.trim();
		}
	}
	Some((name, version, manifest.is_some(), Transfer {
		line: original,
		kind,
		state,
		size,
		fraction,
	}))
}

/// A plan lists `name [old ->] new [(size)]`. An individual upgrade
/// names the package in its heading and prints `[old] -> new [options]`.
fn plan<'a>(line: &'a str, named: Option<&'a str>) -> Option<Package<'a>> {
	let (name, versions) = match named {
		Some(name) => (name, line),
		None => line.split_once(char::is_whitespace)?,
	};
	if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || name.ends_with(':') {
		return None;
	}
	let versions = versions.trim();
	let (versions, size) =
		if let Some((before, size)) = versions.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
			(before.trim_end(), size)
		} else {
			(versions, "")
		};
	let (from, to) = match versions
		.split_once("->")
		.or_else(|| versions.split_once('→'))
	{
		Some((from, to)) => (from.trim_end(), to.trim_start()),
		None if named.is_none() && !versions.contains(char::is_whitespace) => ("", versions),
		None => return None,
	};
	// The target can be `latest HEAD`, not necessarily one word.
	let to = to
		.split_once(" --")
		.map_or(to, |(version, _)| version.trim_end());
	if to.is_empty() {
		return None;
	}
	Some(Package { name, from, to, size, ..Package::default() })
}

/// Homebrew's installation badge can be customized or disabled. Identify
/// the receipt by its Cellar path and file count or cask success message.
fn receipt(line: &str) -> Option<(&str, &str, bool)> {
	if let Some(done) = line.strip_suffix(['.', '!']).and_then(|s| {
		s.strip_suffix(" was successfully upgraded")
			.or_else(|| s.strip_suffix(" was successfully installed"))
	}) {
		return Some((done.split_whitespace().next_back()?, line, true));
	}
	let (heading, files) = line.rsplit_once(": ")?;
	let path = heading.split_whitespace().next_back()?;
	let (_, package) = path.rsplit_once("/Cellar/")?;
	if !files.starts_with(|c: char| c.is_ascii_digit()) || !files.contains(" file") {
		return None;
	}
	let (name, _) = package.split_once('/')?;
	Some((name, path, false))
}

/// Fall back to the ordinary step list for older or unrecognized output.
pub(super) fn view(texts: &[&str], status: Option<i32>) -> Option<Node> {
	let mut packages = Packages::default();
	let mut manifests = Packages::default();
	let mut title = None;
	let mut update = None;
	let mut fetching = None;
	let mut manifest_label = None;
	let mut action = None;
	let mut notes = Vec::new();
	let mut detail = None;
	let mut planning = false;
	let mut upgrading = None;
	let mut plan_number = 0;
	let mut prompt = None;
	for line in texts.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
		prompt = None;
		let named = upgrading.take();
		if let Some((name, version, manifest, transfer)) = transfer(line) {
			let group = if manifest {
				&mut manifests
			} else {
				&mut packages
			};
			let cask = transfer.kind == "Cask";
			let Some(name) = group.transfer_name(name, version, &transfer) else {
				// A clipped name can match multiple planned packages. Show
				// the transfer without inventing another package.
				if notes.len() < MAX_ROWS && (transfer.state == "Failed" || !transfer.complete()) {
					let tone = if transfer.state == "Failed" {
						"error"
					} else {
						"muted"
					};
					notes.push(build::text(vec![span(line, tone)]));
				}
				continue;
			};
			let row = group.package(name, version, Some(cask), 0);
			if row.to.is_empty() {
				row.to = version;
			}
			row.transfer = Some(transfer);
			continue;
		}
		if (planning || named.is_some())
			&& detail.is_none()
			&& !line.contains("? [")
			&& !line.ends_with(['?', ':'])
			&& let Some(p) = plan(line, named)
		{
			let group = if planning { plan_number } else { 0 };
			let row = match named.and_then(|_| packages.transition(&p)) {
				Some(i) => &mut packages.rows[i],
				None => packages.package(p.name, p.to, None, group),
			};
			if planning {
				row.plan = group;
				row.size = p.size;
			}
			if !p.from.is_empty() {
				row.from = p.from;
			}
			row.to = p.to;
			continue;
		}
		// A custom install badge can look like a generic step heading.
		if let Some((name, receipt, cask)) = receipt(line) {
			detail = None;
			action = None;
			let version = if cask {
				""
			} else {
				receipt.rsplit('/').next().unwrap_or_default()
			};
			if packages.index.contains_key(packages.key(name)) {
				let row = packages.package(name, version, Some(cask), 0);
				if row.to.is_empty() {
					row.to = version;
				}
				row.receipt = Some(receipt);
			} else if notes.len() < MAX_ROWS {
				notes.push(build::text(vec![span(line, "success")]));
			}
			continue;
		}
		// Keep subprocess diagnostics (sudo, curl, installer, etc.)
		// even when Homebrew follows them with its own error.
		if line.starts_with("Warning:") {
			detail = Some("warning");
		} else if line.starts_with("Error:") {
			detail = Some("error");
		} else if let Some(step) = line.strip_prefix("==> ") {
			// Only a new heading can interrupt a multi-line diagnostic.
			// A question in its body is part of the message.
			if step.contains("? [") || step.ends_with('?') {
				prompt = Some(step);
				detail = None;
				planning = false;
				continue;
			}
			// Grouped caveats introduce each formula with another heading.
			// Keep the subsequent service or shell instructions with it.
			let caveat = detail == Some("") && !step.contains(char::is_whitespace);
			detail = None;
			action = None;
			planning = (step.starts_with("Would upgrade ") || step.starts_with("Upgrading "))
				&& step.contains("outdated package");
			if planning {
				plan_number += 1;
				title = Some(step.trim_end_matches(':'));
			} else if let Some((label, names)) = step
				.split_once(" for:")
				.filter(|(label, _)| *label == "Fetching downloads")
			{
				fetching = Some(label);
				// In the absence of a confirmation prompt this is the plan.
				// Seed the same rows before dependency transfers start so
				// neither completion order nor shared basenames change the count.
				plan_number += 1;
				for name in names.split_whitespace().filter(|&s| s != "and") {
					let name = name.trim_end_matches(',');
					if name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
						let key = packages.key(name);
						let name = if key == token(name) { name } else { key };
						packages.package(name, "", None, plan_number).plan = plan_number;
					}
				}
			} else if step == "Downloading bottle manifests" {
				manifest_label = step.strip_prefix("Downloading ");
			} else if step.starts_with("Updated Homebrew from ") {
				update = Some(step);
			} else if let Some(name) = step
				.strip_prefix("Upgrading ")
				.filter(|n| !n.contains(char::is_whitespace))
			{
				upgrading = Some(name);
				action = Some(step);
			} else if step == "Caveats"
				|| step == "Installation times"
				|| caveat
				|| step.starts_with("Would ")
				|| step.starts_with("Upgraded ")
				|| step.starts_with("Not upgrading ")
				|| step.starts_with("Built ")
				|| step.starts_with(|c: char| c.is_ascii_digit())
			{
				// Homebrew surrounds the requested upgrades with dependency,
				// pinned, deprecated and source-build sections. Preserve their
				// headings and rows without counting them as downloads.
				detail = Some("");
			} else if !packages.rows.is_empty() {
				action = Some(step);
			}
			if detail.is_none() {
				continue;
			}
		} else if detail.is_none() && !line.starts_with('#') {
			// Retain diagnostics from arbitrary install scripts, including
			// those before Homebrew's own error. An unrecognized live
			// tail can also be a prompt in any language.
			let question = line.ends_with(['?', ':']) || line.contains("? [");
			if !question
				&& !packages.rows.is_empty()
				&& (status.is_some_and(|code| code != 0) || line.contains(": "))
			{
				if notes.len() < MAX_ROWS {
					notes.push(build::text(vec![span(line, "")]));
				}
			} else {
				prompt = Some(line);
			}
		}
		if let Some(style) = detail
			&& notes.len() < MAX_ROWS
		{
			notes.push(build::text(vec![span(line, style)]));
		}
	}
	if packages.rows.is_empty() && manifests.rows.is_empty() {
		return None;
	}
	let live = status.is_none();
	let mut parts = Vec::new();
	if let Some(update) = update {
		parts.push(build::text(vec![span(update, "muted")]));
	}
	if packages.rows.is_empty() {
		parts.push(manifests.table(live));
	} else {
		let total = packages.rows.len();
		let installed = packages.rows.iter().filter(|p| p.receipt.is_some()).count();
		let mut head = Vec::new();
		let mut progress = None;
		if live
			&& installed == 0
			&& action.is_none()
			&& let Some(label) = fetching
		{
			let done = packages
				.rows
				.iter()
				.filter(|p| p.transfer.as_ref().is_some_and(Transfer::complete))
				.count();
			head.push(span(label, "strong"));
			head.push(span(format!("  {done}/{total}"), "num"));
			progress = Some(done as f64 / total as f64);
		} else if live
			&& installed == 0
			&& action.is_none()
			&& let Some(label) = title
		{
			head.push(span(label, "strong"));
		} else {
			head.push(span(stencil_i18n::tr!("counts.packages", count = total), "strong"));
			if installed > 0 {
				head.push(span(
					format!("  ·  {}  {installed}/{total}", stencil_i18n::tr!("system.installed")),
					"num",
				));
				if live && installed < total {
					progress = Some(installed as f64 / total as f64);
				}
			}
		}
		if progress.is_none()
			&& live
			&& fetching.is_none()
			&& !manifests.rows.is_empty()
			&& let Some(label) = manifest_label
		{
			let verified = manifests
				.rows
				.iter()
				.filter(|p| p.transfer.as_ref().is_some_and(|t| t.state == "Verified"))
				.count();
			head.push(span(format!("  ·  {label}  {verified}/{}", manifests.rows.len()), "muted"));
		}
		parts.push(if progress.is_some() {
			build::progress(progress, head)
		} else {
			build::text(head)
		});
		parts.push(packages.table(live));
		// A manifest can fail before the actual bottle download starts.
		// Don't hide it when the plan takes over from the manifest table.
		for t in manifests
			.rows
			.iter()
			.filter_map(|p| p.transfer.as_ref())
			.filter(|t| t.state == "Failed")
			.take(MAX_ROWS)
		{
			parts.push(build::text(vec![span(t.line, "error")]));
		}
	}
	if live && let Some(step) = action {
		parts.push(build::text(vec![span(step, "")]));
	}
	parts.extend(notes);
	if live && let Some(prompt) = prompt {
		parts.push(build::text(vec![span(prompt, "strong")]));
	}
	Some(build::col(parts).prop("gap", "xs"))
}
