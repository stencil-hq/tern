//! An omp subagent on the phone: who you are talking to, in the top bar,
//! and what you can do to it, in ⋯.
//!
//! While the focused pane's omp shows a subagent
//! ([`tern_surface::View::viewing`]), the top bar's title gives way to the
//! agent's warm pill (`button.ph-agent`, `#tn-ph-top.ph-agented`): its name
//! with a chevron, and under it a status dot, `running` or `idle`, and its
//! model. A tap (a medium impact as the sheet rises) opens omp's agent hub, to
//! move sideways to another agent ([`title`]). Back, named for the parent, and
//! the edge swipe are the one back rule's ([`super::phone_nav`]).
//!
//! ⋯ (the pane & tab sheet, [`super::phone_actions`]) starts with the agent
//! ([`actions`]), under the way to the chat's Prompts ([`prompts`]): what it
//! was asked, its model, who spawned it, its cost and context, then All agents,
//! Find in transcript, Stop turn while it runs and Kill…, which says what stops
//! and what stays before it kills it (a warning as it asks, success as the hub
//! shows it killed). On the main session it starts with All agents while the
//! session has any, the way in besides a hold on the composer.

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;
use tern_surface::{View, agents::Viewing};

use super::{
	Tern,
	commands::Command,
	phone,
	phone_sheet::{self, Row},
	touch::{self, Haptic},
};

/// The agent's pill in the top bar, mounted the first time a subagent
/// shows (a field of [`Tern`]).
#[derive(Default)]
pub struct Pill {
	/// `button.ph-agent`, once mounted.
	root: Option<NodeId>,
}

/// Keeps the top bar's agent pill: the subagent the focused pane's omp
/// shows, while the phone shell is on (the title shows otherwise); returns
/// it.
pub fn title(app: &mut Tern) -> Option<Viewing> {
	let viewing = if phone::on(app) { viewing(app) } else { None };
	let mounted = app.phone_ui.agent.root;
	if mounted.and_then(|root| app.ui.state::<Viewing>(root)) == viewing.as_ref() {
		return viewing;
	}
	let top = phone::top_bar(app);
	app.ui.toggle_class(top, "ph-agented", viewing.is_some());
	let Some(v) = &viewing else {
		if let Some(root) = mounted {
			let _ = app.ui.take_state::<Viewing>(root);
			app.ui.patch_attr(root, "hidden", true);
		}
		return None;
	};
	let root = mounted.unwrap_or_else(|| {
		let head = phone::title_button(app);
		let ui = &mut app.ui;
		let root = ui!(retain ui, top =>
			<button class="ph-agent tp-press tp-btn" aria-haspopup="dialog"
				on:click={|doc, ev| {
					let pill = ev.current;
					crate::view::defer(doc, move |app| {
						if app.ui.state::<Viewing>(pill).is_some() && phone::on(app) {
							open_hub(app);
						}
					});
				}}/>
		);
		let after = ui
			.children(top)
			.windows(2)
			.find(|pair| pair[0] == head)
			.map(|pair| pair[1]);
		ui.insert_before(top, root, after);
		app.phone_ui.agent.root = Some(root);
		root
	});
	let state = if v.running {
		tr!("phone.agent.running")
	} else {
		tr!("phone.agent.idle")
	};
	let model = v.model.as_deref().map_or_default(|m| format!(", {m}"));
	let label =
		tr!("phone.agent.agent_accessibility", agent = &v.agent, state = &state, model = &model,);
	ui!(patch &mut app.ui, root =>
		<button class:run={v.running} hidden={false} aria-label={label}
			title={tr!("phone.agent.agents_title", agent = &v.agent)}>
			<span class="pa-t"><span class="pa-nm">{&v.agent}</span><i:chev/></span>
			<span class="pa-sub">
				<i class="pa-dot" aria-hidden="true"/>
				<span class="pa-st">{state}</span>
				<span class="pa-md">{v.model.as_deref().unwrap_or_default()}</span>
			</span>
		</button>
	);
	app.ui.set_state(root, v.clone());
	viewing
}

/// The subagent the focused pane's omp shows.
fn viewing(app: &Tern) -> Option<Viewing> {
	let id = app.session.focus_id()?;
	let surface = app
		.session
		.pane(id)?
		.term
		.as_ref()?
		.screen()
		.surfaces()
		.live()?;
	View::viewing(surface)
}

/// Runs `f` on the focused pane's live omp view; re-renders when it acted.
fn with_view(app: &mut Tern, f: impl FnOnce(&mut View, &mut Document) -> bool) -> bool {
	let Some(pane) = app.session.focus_id() else {
		return false;
	};
	let Tern { session, stage, ui, .. } = app;
	let Some(term) = session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	let Some(view) = stage.surfaces_only_mut(pane).and_then(|v| v.live_mut(term)) else {
		return false;
	};
	let acted = f(view, ui);
	if acted {
		app.render();
	}
	acted
}

/// The pill's tap: omp's agent hub rises.
fn open_hub(app: &mut Tern) {
	if with_view(app, View::open_hub) {
		touch::haptic(app, Haptic::Medium);
	}
}

/// A rail tap opens the sheet directly. The pane menu reaches the same
/// list without a scroll gesture, including from the live end.
pub fn prompts(app: &mut Tern, id: u64) {
	phone_sheet::open(app, phone_sheet::Spec::new(tr!("phone.agent.prompts")), move |app, parts| {
		prompt_rows(app, id, parts.page);
	});
}

fn prompt_rows(app: &mut Tern, id: u64, page: NodeId) {
	let Some(handle) = app.stage.grid_handle(id) else {
		return;
	};
	let ui = &mut app.ui;
	let group = phone_sheet::group(ui, page, &tr!("phone.agent.prompts"));
	handle.with_grid(ui, |grid, ui| {
		for stencil_termview::Prompt { key, id: prompt, label, current } in grid.phone_prompts() {
			let mut row = Row::new(label.as_ref()).on_click(move |doc| {
				let prompt = prompt.clone();
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					let term = app.session.term_or_mirror_mut(id);
					handle.with_term(&mut app.ui, term, |grid, ui, term| {
						if let Some(term) = term {
							grid.show_prompt(ui, term, key, &prompt);
						}
					});
				});
			});
			if current {
				row = row.current();
			}
			let button = row.mount(ui, group);
			if current {
				ui.after_layout(page, move |doc| {
					if let Some(body) = doc.parent(page) {
						doc.scroll_into_view_within(button, body, stencil_ui::ScrollBlock::Center);
					}
				});
			}
		}
	});
}

/// The agent group heading the ⋯ sheet's `page` (see the module docs):
/// while a subagent shows, it; on the main session, All agents while the
/// session has any.
pub fn actions(app: &mut Tern, page: NodeId) {
	if !phone::on(app) {
		return;
	}
	if let Some(id) = app.session.focus_id()
		&& let Some(grid) = app.stage.grid_handle(id).and_then(|h| h.get(&app.ui))
		&& !grid.phone_prompts().is_empty()
	{
		let group = phone_sheet::group(&mut app.ui, page, &tr!("phone.agent.prompts"));
		Row::new(tr!("phone.agent.prompts"))
			.chevron()
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::push(app, tr!("phone.agent.prompts"), move |app, page| {
						prompt_rows(app, id, page);
					});
				});
			})
			.mount(&mut app.ui, group);
	}
	let Some(v) = viewing(app) else {
		if has_hub(app) {
			let group = phone_sheet::group(&mut app.ui, page, &tr!("phone.agent.agents"));
			all_agents(&mut app.ui, group);
		}
		return;
	};
	let ui = &mut app.ui;
	phone_sheet::section(ui, page, &v.agent);
	let facts = phone_sheet::group(ui, page, &tr!("phone.agent.agent_facts", agent = &v.agent));
	if let Some(task) = &v.assignment {
		ui!(retain ui, facts =>
			<div class="ps-row pa-assign" role="note">
				<span class="pa-by">{tr!("phone.agent.assigned_by", parent = &v.parent)}</span>
				<span class="pa-task">{task.clone()}</span>
			</div>
		);
	}
	let state = if v.running {
		tr!("phone.agent.running")
	} else {
		tr!("phone.agent.idle")
	};
	Row::new(tr!("phone.agent.status"))
		.icon(Icon::Activity)
		.value(state)
		.mount(ui, facts);
	if let Some(model) = &v.model {
		Row::new(tr!("phone.agent.model"))
			.icon(Icon::Cpu)
			.value(model.clone())
			.mount(ui, facts);
	}
	Row::new(tr!("phone.agent.spawned_by"))
		.icon(Icon::Users)
		.value(v.parent.clone())
		.mount(ui, facts);
	if let Some(cost) = &v.cost {
		Row::new(tr!("phone.agent.cost"))
			.icon(Icon::Gauge)
			.value(cost.clone())
			.mount(ui, facts);
	}
	if let Some((fill, label)) = &v.context {
		let row = Row::new(tr!("phone.agent.context"))
			.icon(Icon::Layers)
			.value(label.clone())
			.mount(ui, facts);
		let meter = ui!(retain ui, row =>
			<span class="pa-meter" role="meter" aria-label={tr!("phone.agent.context")}><i/></span>
		);
		ui.set_attr(meter, "aria-valuenow", format!("{:.0}", fill * 100.0));
		if let Some(&bar) = ui.children(meter).first() {
			ui.style(bar)
				.set(stencil_ui::css::Property::Width, stencil_ui::css::Length::Percent(fill * 100.0));
		}
		ui.toggle_class(meter, "warn", *fill >= 0.66);
	}
	let group = phone_sheet::group(ui, page, &tr!("phone.agent.agent_actions", agent = &v.agent));
	all_agents(ui, group);
	Row::new(tr!("phone.agent.find_in_transcript"))
		.icon(Icon::Search)
		.key("agent-find")
		.on_click(|doc| {
			crate::view::defer(doc, |app| {
				phone_sheet::close(app);
				Command::Find.run(app);
			})
		})
		.mount(ui, group);
	if v.running {
		Row::new(tr!("phone.agent.stop_turn"))
			.icon(Icon::Stop)
			.key("agent-stop")
			.on_click(|doc| {
				crate::view::defer(doc, |app| {
					phone_sheet::close(app);
					if with_view(app, |v, _| v.interrupt()) {
						touch::haptic(app, Haptic::Rigid);
					}
				})
			})
			.mount(ui, group);
	}
	let agent = v.agent.clone();
	Row::new(tr!("phone.agent.kill_agent_action", agent = &v.agent))
		.icon(Icon::XCircle)
		.destructive()
		.key("agent-kill")
		.on_click(move |doc| {
			let agent = agent.clone();
			crate::view::defer(doc, move |app| kill_page(app, agent));
		})
		.mount(ui, group);
}

/// The All agents row in `group`: omp's agent hub rises.
fn all_agents(ui: &mut Document, group: NodeId) {
	Row::new(tr!("phone.agent.all_agents"))
		.icon(Icon::Users)
		.chevron()
		.key("agents")
		.on_click(|doc| {
			crate::view::defer(doc, |app| {
				phone_sheet::close(app);
				open_hub(app);
			})
		})
		.mount(ui, group);
}

/// Whether the focused pane's omp shows a way into its agent hub.
fn has_hub(app: &Tern) -> bool {
	let Some(pane) = app.session.focus_id() else {
		return false;
	};
	let Some(term) = app.session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	app.stage
		.surfaces(pane)
		.and_then(|views| views.live(term))
		.is_some_and(View::has_hub)
}

/// Kill's confirmation, pushed in the sheet: what stops and what stays,
/// then the red Kill and Cancel.
fn kill_page(app: &mut Tern, agent: String) {
	touch::haptic(app, Haptic::Warning);
	phone_sheet::push(
		app,
		tr!("phone.agent.kill_agent_question", agent = &agent),
		move |app, page| {
			let ui = &mut app.ui;
			ui!(retain ui, page =>
				<p class="pa-warn">
					{tr!("phone.agent.kill_warning", agent = &agent)}
				</p>
			);
			let group = phone_sheet::group(ui, page, &tr!("phone.agent.kill"));
			let name = agent.clone();
			Row::new(tr!("phone.agent.kill_agent", agent = &agent))
				.icon(Icon::XCircle)
				.destructive()
				.key("agent-kill-confirm")
				.on_click(move |doc| {
					let name = name.clone();
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						with_view(app, |v, _| v.kill(&name));
					});
				})
				.mount(ui, group);
			Row::new(tr!("phone.agent.cancel"))
				.key("agent-kill-cancel")
				.on_click(|doc| {
					crate::view::defer(doc, |app| {
						phone_sheet::pop(app);
					})
				})
				.mount(ui, group);
		},
	);
}
