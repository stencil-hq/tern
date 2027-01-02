//! Compactions and plans: reducer handling for compaction progress and plan
//! documents.

use super::*;

impl Transcript {
	/// A `compaction_update`: the first one places the compaction, later
	/// ones patch it (an omitted `summary` / `error` keeps its value, `null`
	/// or `[]` clears it; an unknown status keeps the old one).
	pub(super) fn compaction_update(&mut self, update: acp::CompactionUpdate, now: u64) {
		let id = update.compaction_id.0.to_string();
		let status = match update.status {
			acp::CompactionStatus::InProgress => Some(CompactionStatus::Running),
			acp::CompactionStatus::Completed => Some(CompactionStatus::Done),
			acp::CompactionStatus::Failed => Some(CompactionStatus::Failed),
			acp::CompactionStatus::Cancelled => Some(CompactionStatus::Cancelled),
			_ => None,
		};
		let summary = update
			.summary
			.as_opt_ref()
			.map(|blocks| blocks.map_or_default(|blocks| summary_text(blocks)));
		let error = update.error.as_opt_ref().map(Option::<&String>::cloned);
		self.with_compaction(&id, now, |c| {
			if let Some(status) = status {
				c.status = status;
			}
			if let Some(summary) = summary {
				c.summary = summary;
			}
			if let Some(error) = error {
				c.error = error;
			}
			c.took = match c.status {
				CompactionStatus::Running => None,
				_ => c.took.or_else(|| Some(now.saturating_sub(c.started))),
			};
		});
	}

	/// Runs `f` on compaction `id`, placing a running one in the turn
	/// updates land in first when it is new.
	pub(super) fn with_compaction(&mut self, id: &str, now: u64, f: impl FnOnce(&mut Compaction)) {
		if !self.compactions.contains_key(id) {
			let compaction = Compaction {
				id:      id.to_owned(),
				status:  CompactionStatus::Running,
				summary: String::new(),
				error:   None,
				started: now,
				took:    None,
				tokens:  (0, 0),
			};
			let at = self.with_turn(now, |turn, index| {
				end_thinking(turn, now);
				turn.blocks.push(Block::Compaction(compaction));
				Loc { entry: index, slot: Slot::Block(turn.blocks.len() - 1) }
			});
			self.compactions.insert(id.to_owned(), at);
		}
		let Some(&Loc { entry, slot: Slot::Block(i) }) = self.compactions.get(id) else {
			return;
		};
		let Some(item) = self.items.get_mut(entry) else {
			return;
		};
		if let Entry::Turn(turn) = &mut item.entry
			&& let Some(Block::Compaction(c)) = turn.blocks.get_mut(i)
		{
			f(c);
			item.rev += 1;
		}
	}

	/// The turn's plan: replaced where it is (an earlier segment of the live
	/// turn too), else a new block.
	pub(super) fn plan(&mut self, entries: Vec<acp::PlanEntry>, now: u64) {
		let earlier = self.segments.iter().rev().copied().find(|&index| {
			matches!(
				self.items.get(index).map(|item| &item.entry),
				Some(Entry::Turn(turn)) if turn.blocks.iter().any(|b| matches!(b, Block::Plan(_)))
			)
		});
		if let Some(item) = earlier.and_then(|index| self.items.get_mut(index))
			&& let Entry::Turn(turn) = &mut item.entry
			&& let Some(Block::Plan(old)) =
				turn.blocks.iter_mut().find(|b| matches!(b, Block::Plan(_)))
		{
			*old = entries;
			item.rev += 1;
			return;
		}
		self.with_turn(now, |turn, _| {
			if let Some(Block::Plan(old)) =
				turn.blocks.iter_mut().find(|b| matches!(b, Block::Plan(_)))
			{
				*old = entries;
			} else {
				end_thinking(turn, now);
				turn.blocks.push(Block::Plan(entries));
			}
		});
	}

	/// A `plan_update`: the plan document of its `planId` is placed in the
	/// turn updates land in the first time and replaced in place after
	/// (shown again when it was removed). A `file` plan naming a local file
	/// reads it now ([`plan_file`]).
	pub(super) fn plan_update(&mut self, content: acp::PlanUpdateContent, now: u64) {
		let (id, body) = match content {
			acp::PlanUpdateContent::Items(plan) => (plan.plan_id, PlanBody::Items(plan.entries)),
			acp::PlanUpdateContent::Markdown(plan) => (plan.plan_id, PlanBody::Markdown(plan.content)),
			acp::PlanUpdateContent::File(plan) => {
				let text = plan_file(&plan.uri);
				(plan.plan_id, PlanBody::File { uri: plan.uri, text })
			},
			_ => {
				tracing::debug!("plan update of an unknown kind; dropped");
				return;
			},
		};
		let id = id.0.to_string();
		if self.plans.contains_key(&id) {
			self.with_plan(&id, |doc| {
				doc.body = body;
				doc.removed = false;
			});
			return;
		}
		let doc = PlanDoc { id: id.clone(), body, removed: false };
		let at = self.with_turn(now, |turn, index| {
			end_thinking(turn, now);
			turn.blocks.push(Block::PlanDoc(doc));
			Loc { entry: index, slot: Slot::Block(turn.blocks.len() - 1) }
		});
		self.plans.insert(id, at);
	}

	/// Runs `f` on plan document `id`, bumping its entry's revision; `false`
	/// when the plan is unknown.
	pub(super) fn with_plan(&mut self, id: &str, f: impl FnOnce(&mut PlanDoc)) -> bool {
		let Some(&Loc { entry, slot: Slot::Block(i) }) = self.plans.get(id) else {
			return false;
		};
		let Some(item) = self.items.get_mut(entry) else {
			return false;
		};
		let Entry::Turn(turn) = &mut item.entry else {
			return false;
		};
		let Some(Block::PlanDoc(doc)) = turn.blocks.get_mut(i) else {
			return false;
		};
		f(doc);
		item.rev += 1;
		true
	}
}
