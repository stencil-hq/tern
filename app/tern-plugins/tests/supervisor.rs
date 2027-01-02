//! Run the supervisor with a controlled clock, sessions and process responses.
//! No live chats or authenticated GitHub requests.
#![cfg(native)]

use mlua::Lua;

fn scenario(code: &str) {
	let lua = Lua::new();
	lua.load(
		r#"
		local store = {}
		local requests, windows, wakes = {}, {}, {}
		local active
		now = 1700000000
		os.time = function() return now end
		exports = {}
		tern = {
			carly = {
				export = function(name, _, fn) exports[name] = fn end,
				context = function() end,
			},
			command = function() end,
			on = function(name, fn)
				if name == "message" then message = fn else active[name] = fn end
			end,
			wake_windows = function()
				for _, cx in windows do
					if not cx.closed then table.insert(wakes, cx) end
				end
			end,
			kv = {
				get = function(k) assert(not active, "UI read storage"); return store[k] end,
				set = function(k, v) assert(not active, "UI wrote storage"); store[k] = v end,
				locked = function(f) assert(not active, "UI locked storage"); return f() end,
			},
			json = { array = function() return {} end, decode = function(text) return text end },
			timer = function(ms, cb)
				if active then
					local cx = active
					cx.timer = cb
					return { cancel = function() cx.timer = nil end }
				end
				local deadline, previous = now + ms / 1000, tick
				local function run()
					if tick == run then tick = previous end
					now = math.max(now, deadline)
					cb()
				end
				tick = run
				return { cancel = function() if tick == run then tick = previous end end }
			end,
			process = { run = function(_, _, cb) table.insert(requests, cb) end },
		}
		function finish(pr, status, total)
			local pulls = { totalCount = total or (pr and 1 or 0), nodes = {pr} }
			local data = { viewer = { login = 'owner', pullRequests = pulls } }
			table.remove(requests, 1)({ status = status or 0, stdout = {data = data} })
		end
		function claim()
			local token = reviews.alerts().notice
			return token and reviews.validate(token).notice or {}
		end
		function deliver()
			local notice = claim()
			if notice.token then reviews.delivered(notice.token, true) end
			return notice.body
		end
		function ui(cx, fn, ...)
			active = cx
			fn(...)
			active = nil
		end
		function open_window(posted, reload)
			local cx = { hosts = {}, notices = {}, toasts = {}, calls = 0 }
			function cx:toast(_, _, body) table.insert(self.toasts, body) end
			function cx:notify(notice)
				table.insert(self.notices, notice.body)
				return posted
			end
			function cx.hosts:send(host, msg)
				assert(host == "local" and active == cx)
				cx.calls += 1
				active = nil
				local response = message({data = msg})
				active = cx
				return {next = function(_, cb)
					if msg.op == cx.hold then
						cx.reply = response
						cx.release = function() ui(cx, cb, response, nil, cx) end
					else
						cb(response, nil, cx)
					end
				end}
			end
			table.insert(windows, cx)
			ui(cx, load_window)
			if reload then
				local start = cx.timer
				cx.timer = nil
				ui(cx, start, cx)
			else
				ui(cx, cx.window_start, cx)
			end
			return cx
		end
		function pump()
			while #wakes > 0 do
				local cx = table.remove(wakes, 1)
				if not cx.closed then ui(cx, cx.host_wake, cx) end
			end
		end
		function fetching() return #requests > 0 end
		first = {id = 'one', createdAt = '2026-12-31T12:00:00Z'}
		thread = { id = 'first', isResolved = false, isOutdated = false, comments = {nodes = {first}} }
		rollup = { state = 'SUCCESS' }
		pr = {
			url = 'https://github.com/owner/repo/pull/5', title = 'Billing', number = 5,
			repository = { nameWithOwner = 'owner/repo' }, mergeable = 'MERGEABLE',
			commits = { nodes = {{ commit = { statusCheckRollup = rollup } }} },
			reviewThreads = { totalCount = 1, nodes = { thread } },
		}
	"#,
	)
	.exec()
	.unwrap();
	let load = lua
		.load(include_str!("../../../sdk/plugins/examples/supervisor/reviews.luau"))
		.set_name("supervisor/reviews.luau")
		.into_function()
		.unwrap();
	lua.globals().set("load_reviews", load).unwrap();
	lua.load("reviews = load_reviews(); require = function() return reviews end")
		.exec()
		.unwrap();
	lua.load(include_str!("../../../sdk/plugins/examples/supervisor/host.luau"))
		.set_name("supervisor/host.luau")
		.exec()
		.unwrap();
	let window = lua
		.load(include_str!("../../../sdk/plugins/examples/supervisor/window.luau"))
		.set_name("supervisor/window.luau")
		.into_function()
		.unwrap();
	lua.globals().set("load_window", window).unwrap();
	lua.load("ui({}, load_window); reviews.enable(true)")
		.exec()
		.unwrap();
	lua.load(code).exec().unwrap();
}

#[test]
fn feedback_survives_detach_but_never_repeats_or_outlives_its_thread() {
	scenario(
		r"
		finish(pr)
		reviews = load_reviews()
		tick()
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
		assert(not deliver())
		tick(); finish(pr)
		assert(not deliver())
		thread.comments.nodes[1] = {id = 'mine', viewerDidAuthor = true}
		tick(); finish(pr)
		assert(not deliver())
		thread.comments.nodes[1] = first
		tick(); finish(pr)
		assert(not deliver())
		thread.comments.nodes[1] = {id = 'withdrawn', createdAt = '2026-12-31T12:00:30Z'}
		tick(); finish(pr)
		thread.comments.nodes[1] = first
		tick(); finish(pr)
		assert(not deliver())
		thread.comments.nodes[1] = {id = 'reply', createdAt = '2026-12-31T12:01:00Z'}
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
		tick(); finish(pr)
		assert(not deliver())
		local reply = thread.comments.nodes[1]
		thread.comments.nodes[1] = {id = 'same-second', createdAt = reply.createdAt}
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
		thread.comments.nodes[1] = reply
		tick(); finish(pr)
		assert(not deliver())
		thread.comments.nodes[1] = first
		tick(); finish(pr)
		assert(not deliver())
		thread.id = 'another'
		tick(); finish(pr)
		assert(deliver() and reviews.brief().pulls[1].unresolved == 1)
		thread.id = 'new'
		tick(); finish(pr)
		thread.isResolved = true
		tick(); finish(pr)
		assert(not deliver() and reviews.brief().pulls[1].unresolved == 0)
		pr.reviewDecision = 'CHANGES_REQUESTED'
		pr.mergeable = 'CONFLICTING'
		rollup.state = 'FAILURE'
		tick(); finish(pr)
		assert(string.find(deliver(), 'and 2 more'))
		pr.mergeable = 'UNKNOWN'
		tick(); finish(pr)
		pr.mergeable = 'CONFLICTING'
		tick(); finish(pr)
		assert(not deliver())
		pr.mergeable = 'MERGEABLE'
		tick(); finish(pr)
		pr.mergeable = 'CONFLICTING'
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: merge conflict')
		tick(); finish(nil)
		assert(#reviews.brief().pulls == 0)
	",
	);
}

#[test]
fn unavailable_storage_at_startup_does_not_disable_the_watch() {
	scenario(
		r"
		finish(nil)
		local get = tern.kv.get
		tern.kv.get = function() error('storage unavailable') end
		reviews = load_reviews()
		local start = tick
		ui({}, load_window)
		assert(not pcall(start))
		tern.kv.get = get
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
	",
	);
}

#[test]
fn a_failed_reservation_does_not_disable_future_alerts() {
	scenario(
		r"
		finish(nil)
		local save = tern.kv.set
		tern.kv.set = function() error('disk full') end
		assert(not pcall(tick))
		tern.kv.set = save
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
	",
	);
}

#[test]
fn stopped_or_failed_poll_cannot_replace_the_last_good_snapshot() {
	scenario(
		r"
		reviews.enable(false)
		reviews.enable(true)
		finish(pr)
		assert(not deliver() and #reviews.brief().pulls == 0)
		finish(pr)
		tick(); finish(nil, 1)
		assert(deliver() == reviews.brief().problem and reviews.brief().pulls[1].number == 5)
		tick(); finish(nil, 1)
		assert(not deliver())
		tick(); finish(pr)
		assert(not reviews.brief().problem and deliver())
		reviews.enable(false)
		assert(not load_reviews().brief().enabled)
	",
	);
}

#[test]
fn an_unknown_conflict_is_not_acknowledged_with_other_feedback() {
	scenario(
		r"
		pr.mergeable = 'CONFLICTING'
		finish(pr)
		pr.mergeable = 'UNKNOWN'
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
		pr.mergeable = 'CONFLICTING'
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: merge conflict')
	",
	);
}

#[test]
fn a_preexisting_window_takes_over_a_new_watch() {
	scenario(
		r"
		finish(nil)
		reviews.enable(false)
		local other = load_reviews()
		local otherTick = tick
		reviews.enable(true)
		finish(nil)
		otherTick()
		tick(); finish(pr)
		assert(other.brief().pulls[1].number == 5)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
	",
	);
}

#[test]
fn stopping_in_another_window_retires_in_flight_polls_and_timers() {
	scenario(
		r"
		local other = load_reviews()
		local scheduled = tick
		other.enable(false)
		finish(pr)
		assert(not reviews.brief().enabled)
		tern.process.run = function() error('unexpected poll') end
		scheduled()
		assert(not reviews.brief().enabled)
	",
	);
}

#[test]
fn a_full_list_keeps_briefings_and_completion_available() {
	scenario(
		r"
		local function add(text) return message({data = {op = 'add', text = text}}) end
		for i = 1, 100 do add(tostring(i)) end
		assert(add('extra').error and add('1').id == 1)
		local report = message({data = {op = 'brief'}})
		assert(#report.priorities == 100 and report.priorities[100].text == '100')
		message({data = {op = 'complete', id = 1}})
		assert(add('extra').id == 101)
	",
	);
}

#[test]
fn returning_to_the_first_page_is_not_new_feedback() {
	scenario(
		r"
		finish(pr)
		assert(deliver())
		local other = table.clone(pr)
		other.url = 'https://github.com/owner/repo/pull/6'
		other.number = 6
		other.reviewThreads = { totalCount = 0, nodes = {} }
		tick(); finish(other, 0, 2)
		tick(); finish(pr, 0, 2)
		assert(not deliver())
		thread.id = 'new'
		tick(); finish(pr, 0, 2)
		tick(); finish(other, 0, 2)
		assert(not deliver())
		tick(); finish(pr, 0, 2)
		assert(deliver())
	",
	);
}

#[test]
fn idle_windows_do_not_poll_for_alerts_or_start_github() {
	scenario(
		r"
		finish(nil)
		reviews.enable(false)
		local a, b = open_window(true), open_window(true, true)
		local calls = a.calls + b.calls
		tick(); pump()
		assert(not a.timer and not b.timer and a.calls + b.calls == calls and not fetching())
		reviews.enable(true)
		finish(nil); pump()
		assert(a.calls + b.calls == calls)
		tick(); finish(pr); pump()
		assert(#a.notices == 1 and #b.notices == 0 and #b.toasts == 0)
		reviews.enable(false)
		pump()
		calls = a.calls + b.calls
		tick(); pump()
		assert(not a.timer and not b.timer and a.calls + b.calls == calls and not fetching())
	",
	);
}

#[test]
fn opening_or_reloading_a_window_catches_up_on_an_undelivered_notice() {
	scenario(
		r"
		finish(pr); pump()
		local cx = open_window(true)
		assert(cx.notices[1] == 'owner/repo#5: unresolved feedback' and not deliver())
		cx.closed = true
		thread.id = 'follow-up'
		tick(); finish(pr); pump()
		local reloaded = open_window(true, true)
		assert(reloaded.notices[1] == 'owner/repo#5: unresolved feedback')
		assert(#open_window(true).notices == 0 and not deliver())
	",
	);
}

#[test]
fn closed_window_releases_alert_and_the_foreground_window_gets_the_fallback() {
	scenario(
		r"
		local closing, nextWindow = open_window(false), open_window(false)
		closing.hold = 'alerts'
		finish(pr); pump()
		local abandoned = closing.reply.notice
		assert(abandoned and not claim().token)
		closing.closed = true
		local foreground = open_window(false)
		nextWindow.hold = 'validate'
		tick(); pump()
		assert(nextWindow.reply.notice.token ~= abandoned and not fetching())
		reviews.delivered(abandoned, true)
		nextWindow.release(); pump()
		assert(#nextWindow.notices == 1 and #foreground.notices == 0)
		for _, cx in {nextWindow, foreground} do
			assert(#cx.toasts == 1 and cx.toasts[1] == 'owner/repo#5: unresolved feedback')
		end
		assert(#open_window(false, true).toasts == 0 and not deliver())
	",
	);
}

#[test]
fn a_thread_started_by_the_viewer_only_alerts_on_a_reviewers_reply() {
	scenario(
		r"
		first.viewerDidAuthor = true
		finish(pr)
		assert(not deliver() and reviews.brief().pulls[1].unresolved == 1)
		thread.comments.nodes[1] = {id = 'withdrawn', createdAt = first.createdAt}
		tick(); finish(pr)
		thread.comments.nodes[1] = first
		tick(); finish(pr)
		assert(not deliver())
		thread.isOutdated = true
		thread.comments.nodes[1] = {id = 'reviewer', createdAt = '2026-12-31T12:02:00Z'}
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
	",
	);
}

#[test]
fn stopping_the_watch_invalidates_a_claim_in_transit() {
	scenario(
		r"
		finish(pr)
		local cx = open_window(true)
		assert(#cx.notices == 1)
		for _, stage in {'alerts', 'validate'} do
			cx.hold = stage
			thread.id = stage
			tick(); finish(pr); pump()
			local release = cx.release
			assert(release)
			cx.hold = nil
			reviews.enable(false)
			if stage == 'validate' then pump() end
			release(); pump()
			assert(#cx.notices == 1 and not reviews.brief().enabled)
			cx.release = nil
			reviews.enable(true)
			finish(nil)
		end
	",
	);
}

#[test]
fn overlapping_wakes_do_not_strand_a_valid_claim_or_replay_a_suppressed_notice() {
	scenario(
		r"
		local cx, other = open_window(false), open_window(false)
		cx.hold = 'validate'
		finish(pr); pump()
		tern.wake_windows(); pump()
		cx.hold = nil
		other.hold = 'validate'
		cx.release(); pump()
		assert(#cx.notices == 1 and #cx.toasts == 1 and other.release)
		other.hold = nil
		reviews.enable(false); pump()
		other.release()
		assert(#other.notices == 0 and #other.toasts == 0)
	",
	);
}

#[test]
fn a_poll_due_during_notification_delivery_waits_for_acknowledgment() {
	scenario(
		r"
		finish(pr)
		now += 290
		local due = tick
		local notice = claim()
		assert(notice.token)
		due()
		reviews.delivered(notice.token, true)
		tick(); finish(pr)
		assert(not deliver())
		thread.id = 'follow-up'
		tick(); finish(pr)
		assert(deliver() == 'owner/repo#5: unresolved feedback')
	",
	);
}

#[test]
fn foreground_fallback_survives_a_poll_due_before_the_wake_arrives() {
	scenario(
		r"
		local cx = open_window(false)
		finish(pr)
		now += 290
		local notice = claim()
		reviews.delivered(notice.token, false)
		tick(); pump()
		assert(#cx.toasts == 1 and cx.toasts[1] == 'owner/repo#5: unresolved feedback')
		tick(); finish(pr)
		assert(not deliver())
	",
	);
}

#[test]
fn a_late_fallback_is_visible_even_when_the_next_fetch_has_started() {
	scenario(
		r"
		local cx = open_window(false)
		finish(pr)
		local due = tick
		local notice = claim()
		due()
		reviews.delivered(notice.token, false)
		finish(pr); pump()
		assert(#cx.toasts == 1 and cx.toasts[1] == 'owner/repo#5: unresolved feedback')
		assert(not deliver())
	",
	);
}

#[test]
fn handoff_rejects_replaced_agents_and_unreachable_hosts() {
	scenario(
		r"
		local a = {pane = 7, state = 'idle', omp_session_file = '/chat.jsonl'}
		local host = {state = 'connected', panes = {7}}
		local cx = {agents = {list = function() return {a} end}, hosts = {list = function() return {host} end}}
		assert(exports.handoff(7, 'old', 'private', cx).status == 'session_changed')
		a.omp_target = 'replacement'
		assert(exports.handoff(7, 'old', 'private', cx).status == 'session_changed')
		a.omp_target = 'old'
		for _, state in {'stalled', 'reconnecting', 'failed'} do
			host.state = state
			assert(exports.handoff(7, 'old', 'private', cx).status == 'disconnected')
		end
		host.state, host.kind = 'connected', 'remote'
		assert(exports.handoff(7, 'old', 'private', cx).status == 'remote')
		host.state, host.panes = 'connected', {1}
		assert(exports.handoff(7, 'old', 'private', cx).status == 'disconnected')
	",
	);
}

#[test]
fn briefing_reads_each_other_window_once_and_keeps_partial_results() {
	scenario(
		r"
		local callbacks = {}
		tern.process.run = function(argv, _, cb)
			local key = argv[table.find(argv, '--window') + 1]
			assert(not callbacks[key] and table.find(argv, '--json'))
			if key == '2' then
				assert(argv[2] == 'inspect' and table.find(argv, '--windows'))
			else
				assert(argv[2] == 'agents' and table.find(argv, '--summary'))
			end
			callbacks[key] = cb
		end
		local report
		message({window = '2', data = {op = 'brief'}, reply = function(_, result) report = result end})
		callbacks['2']({status = 0, stdout = {'', '2', '3'}})
		callbacks['3']({status = 2, stdout = '', stderr = 'unknown flag --summary'})
		assert(not report)
		callbacks['']({status = 0, stdout = {
			{pane = 1, host = 2, cwd = '/repo', state = 'working'},
		}})
		assert(report.scope_error and #report.other == 1)
		local p = report.other[1]
		assert(p.window == '' and p.pane == 1 and p.cwd == '/repo' and p.state == 'working')
		assert(p.host == 2 and not p.last_message and not p.omp_target)
	",
	);
}
