stencil_i18n::catalog! {
	domain: "stencil-ui",
	files: ["locales/messages.toml"],
}

#[cfg(test)]
mod tests {
	use accesskit::{TextDirection, TreeUpdate};
	use stencil_i18n::{Locale, with_locale};

	use super::CATALOG;
	use crate::{AttrValue, Document, Shortcut, Tag, a11y, style, text::Direction};

	#[test]
	fn catalog_validates() {
		assert!(CATALOG.validate().is_ok());
	}

	#[test]
	fn localizes_shortcut_labels_without_changing_bindings() {
		let chord = "cmd+space".parse::<Shortcut>().unwrap();
		with_locale(Locale::EN, || {
			assert_eq!(chord.caps(), ["⌘", "Space"]);
			let error = "cmd+something".parse::<Shortcut>().unwrap_err();
			assert_eq!(error.to_string(), "unknown key `something`");
		});
		with_locale(Locale::EN_XA, || {
			let caps = chord.caps();
			assert_eq!(caps[0], "⌘");
			assert_ne!(caps[1], "Space");
			assert_eq!(chord.to_string(), "cmd+space");
		});
	}

	#[test]
	fn document_syncs_locale_without_dirtying_an_unchanged_root() {
		let mut ui = with_locale(Locale::EN, Document::new);
		let root = ui.root();
		let body = ui.body();
		let input = ui.create(Tag::Input);
		ui.append(body, input);
		ui.set_input_value(input, "אב ab");
		ui.flush();

		let check_attrs = |doc: &Document, lang, dir| {
			assert_eq!(doc.attr(root, "lang").and_then(AttrValue::text).as_deref(), Some(lang));
			assert_eq!(doc.attr(root, "dir").and_then(AttrValue::text).as_deref(), Some(dir));
		};
		check_attrs(&ui, "en", "ltr");
		assert_eq!(style::direction(&ui, input), Direction::Ltr);

		let ar = Locale::parse("ar").unwrap();
		with_locale(ar, || {
			assert!(ui.sync_locale());
			check_attrs(&ui, "ar", "rtl");
			ui.flush();
			assert_eq!(style::direction(&ui, input), Direction::Rtl);
			assert!(
				ui.node(input)
					.layout
					.inline
					.as_ref()
					.unwrap()
					.paragraph
					.is_rtl()
			);

			let generation = ui.generation();
			assert!(!ui.sync_locale());
			assert_eq!(ui.generation(), generation);
		});
		with_locale(Locale::EN, || {
			assert!(ui.sync_locale());
			check_attrs(&ui, "en", "ltr");
			ui.flush();
			assert_eq!(style::direction(&ui, input), Direction::Ltr);
			assert!(
				!ui.node(input)
					.layout
					.inline
					.as_ref()
					.unwrap()
					.paragraph
					.is_rtl()
			);
		});
	}

	#[test]
	fn accesskit_carries_root_metadata_and_inherits_ignored_element_overrides() {
		fn metadata(
			update: &TreeUpdate,
			id: accesskit::NodeId,
		) -> (Option<&str>, Option<TextDirection>) {
			let node = &update.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
			(node.language(), node.text_direction())
		}

		let mut doc = with_locale(Locale::EN, Document::new);
		let button = doc.create(Tag::Button);
		doc.append_text(button, "Action");
		doc.append(doc.body(), button);
		doc.flush();
		let first = doc.accessibility_update(None, false).unwrap();
		let window = first.tree.as_ref().unwrap().root;
		assert_eq!(metadata(&first, window), (Some("en"), Some(TextDirection::LeftToRight)));

		with_locale(Locale::parse("ar").unwrap(), || {
			assert!(doc.sync_locale());
		});
		doc.set_attr(doc.body(), "lang", "fr");
		doc.set_attr(doc.body(), "dir", "ltr");
		doc.flush();
		let change = doc.accessibility_update(None, false).unwrap();
		assert!(change.tree.is_none());
		assert_eq!(metadata(&change, window), (Some("ar"), Some(TextDirection::RightToLeft)));
		assert_eq!(
			metadata(&change, a11y::node_id(button)),
			(Some("fr"), Some(TextDirection::LeftToRight))
		);
		doc.remove_attr(doc.body(), "lang");
		doc.remove_attr(doc.body(), "dir");
		doc.flush();
		let change = doc.accessibility_update(None, false).unwrap();
		assert_eq!(metadata(&change, a11y::node_id(button)), (None, None));
	}
}
