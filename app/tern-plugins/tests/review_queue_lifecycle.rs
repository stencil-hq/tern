//! Review Queue discards work from replaced block instances.
#![cfg(native)]

use mlua::Lua;

// Execute the real example with a controlled scheduler/process boundary. No
// wall-clock sleeps or changes to its production polling/timeout constants.
fn scenario(code: &str) {
	let lua = Lua::new();
	lua.load(
		r#"
		panes = { [9] = true, [10] = true }
		timers = {}
		requests = {}
		now = 0
		tern = {
			ui = {},
			pane = { list = function()
				local out = {}
				for pane in panes do table.insert(out, { pane = pane }) end
				return out
			end },
			json = { decode = function(text)
				if text == "[]" then return {} end
				return {{
					repository = { nameWithOwner = "owner/repo" },
					number = 42, title = text, author = { login = "reviewer" },
					url = "https://github.com/owner/repo/pull/42",
					createdAt = "2026-09-30T14:03:11Z", isDraft = false,
				}}
			end },
			block = { define = function(name, def)
				assert(name == "queue")
				queue = def
			end },
			process = { run = function(argv, opts, callback)
				assert(argv[1] == "gh")
				assert(opts.timeout_ms == 30000)
				table.insert(requests, callback)
			end },
			timer = function(ms, callback)
				assert(ms == 120000)
				local timer = { due = now + ms, callback = callback, canceled = false, fired = false }
				function timer:cancel() self.canceled = true end
				table.insert(timers, timer)
				return timer
			end,
		}
		function context(pane)
			local cx = { pane = pane, rows = 24, cols = 80, renders = 0 }
			function cx:render() self.renders += 1 end
			return cx
		end
		function pending()
			local n = 0
			for _, timer in timers do
				if not timer.canceled and not timer.fired then n += 1 end
			end
			return n
		end
		function advance(ms)
			now += ms
			local due = {}
			for _, timer in timers do
				if not timer.canceled and not timer.fired and timer.due <= now then
					timer.fired = true
					table.insert(due, timer)
				end
			end
			for _, timer in due do timer.callback() end
		end
		function finish(n, text, status)
			requests[n]({ status = status or 0, stdout = text, stderr = "failure", timed_out = false })
		end
		function refresh(state)
			queue.key(state, { name = "r", text = "r" }, state.cx)
		end
	"#,
	)
	.exec()
	.unwrap();
	lua.load(include_str!("../../../sdk/plugins/examples/review-queue/host.luau"))
		.set_name("review-queue/host.luau")
		.exec()
		.unwrap();
	lua.load(code).exec().unwrap();
}

#[test]
fn restart_rejects_old_process_results_and_canceled_timer_callbacks() {
	scenario(
		r#"
		local old = queue.init(context(9), {}, nil)
		local old_timer = old.timer
		local current = queue.init(context(9), {}, { drafts = true })
		local current_timer = current.timer
		assert(old_timer.canceled and old.timer == nil)
		assert(pending() == 1 and #requests == 2)
		assert(current.drafts)
		-- Deliver an already-dispatched callback even though it was canceled.
		old_timer.callback()
		finish(1, "stale success")
		finish(1, "stale error", 1)
		refresh(old)
		assert(old.prs == nil and old.problem == nil and old.cx.renders == 0)
		assert(current.loading and current.prs == nil)
		assert(not current_timer.canceled and pending() == 1 and #requests == 2)
		finish(2, "current")
		assert(current.prs[1].title == "current" and current.cx.renders == 1)
		advance(120000)
		assert(#requests == 3 and pending() == 1)
		finish(3, "next")
		assert(current.prs[1].title == "next")
	"#,
	);
}

#[test]
fn repeated_restarts_keep_one_chain_and_release_previous_lists() {
	scenario(
		r#"
		local state = queue.init(context(9), {}, nil)
		for i = 1, 8 do
			finish(i, "loaded")
			assert(#state.prs == 1)
			local previous = state
			state = queue.init(context(9), {}, nil)
			assert(previous.prs == nil and #previous.shown == 0 and previous.cursor == nil)
			assert(previous.fetched == nil and previous.timer == nil)
			assert(pending() == 1 and #requests == i + 1)
		end
		refresh(state) -- The initial request is still running.
		assert(#requests == 9)
		finish(9, "[]")
		refresh(state)
		refresh(state)
		assert(#requests == 10 and pending() == 1)
		finish(10, "[]")
		for i = 1, 3 do
			advance(120000)
			assert(#requests == 10 + i and pending() == 1)
			finish(10 + i, "[]")
		end
	"#,
	);
}

#[test]
fn closed_panes_retire_on_process_or_timer_without_affecting_other_runs() {
	scenario(
		r#"
		local closed = queue.init(context(9), {}, nil)
		local other = queue.init(context(10), {}, nil)
		finish(2, "other")
		local closed_timer = closed.timer
		panes[9] = nil
		finish(1, "closed result")
		assert(closed_timer.canceled and closed.timer == nil and not closed.loading)
		assert(closed.prs == nil and closed.cx.renders == 0)
		assert(pending() == 1 and other.prs[1].title == "other")
		advance(120000)
		assert(#requests == 3 and pending() == 1)
		finish(3, "other refreshed")
		panes[10] = nil
		advance(120000)
		assert(#requests == 3 and pending() == 0)
		assert(other.prs == nil and #other.shown == 0 and other.timer == nil)
		-- A reused ID gets its own chain, untouched by old callbacks.
		panes[9] = true
		local replacement = queue.init(context(9), {}, nil)
		closed_timer.callback()
		finish(1, "late closed result")
		assert(#requests == 4 and pending() == 1 and replacement.loading)
		finish(4, "replacement")
		assert(replacement.prs[1].title == "replacement")
	"#,
	);
}
