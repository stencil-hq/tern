--!strict
-- Only the daemon polls. Keep outstanding decisions until a desktop can
-- deliver them, but never announce a problem that has since cleared.
local M = {}
local EVERY = 5 * 60
local QUERY = [[query {
  viewer {
    login
    pullRequests(first: 50, states: OPEN, orderBy: {field: UPDATED_AT, direction: DESC}) {
      totalCount
      nodes {
        url title number isDraft reviewDecision mergeable
        repository { nameWithOwner }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
        reviewThreads(last: 50) {
          totalCount
          nodes { id isResolved comments(last: 1) { nodes { id createdAt viewerDidAuthor } } }
        }
      }
    }
  }
}]]

type Pull = {
	url: string, repo: string, number: number, title: string, draft: boolean,
	review: string?, mergeable: string, checks: string?, unresolved: number, partial: boolean,
}
type Notice = { token: number, expires: number, sent: number?, title: string, body: string }
-- GitHub timestamps have second precision. Remember IDs at the high-water
-- mark so deleting a reply doesn't announce an earlier one from that second.
type Reply = { ids: { [string]: boolean }, createdAt: string }
type History = {
	url: string, issues: { [string]: boolean },
	replies: { [string]: Reply }, pendingReplies: { [string]: Reply },
}
type Watch = {
	login: string?, fetched: number?, problem: string?, total: number?, pulls: { Pull },
	seen: { History }, pending: { [string]: boolean }, reportFailure: boolean?, toast: Notice?,
	due: number, poll: number?, lease: Notice?,
}

local timer: TimerHandle? = nil
local retry: TimerHandle? = nil
local retryToken: number? = nil

-- The daemon normally owns this state. Daemon-free windows have separate
-- workers, so neither a timer nor a delayed callback may rely on a VM copy.
local function currentWatch(): Watch?
	return tern.kv.get("reviews")
end

local function save(w: Watch?)
	tern.kv.set("reviews", w)
end

local function snapshot(viewer: any, previous: Watch): Watch
	local prs = viewer.pullRequests
	local nextWatch: Watch = {
		login = viewer.login, fetched = os.time(), total = prs.totalCount, due = previous.due,
		pulls = tern.json.array(), seen = tern.json.array(), pending = {},
	}
	local history: { [string]: History } = {}
	if previous.login == viewer.login then
		-- Delivery can finish during an in-flight poll after the lease
		-- expires. Other open windows still need the fallback.
		if previous.toast and previous.toast.expires > os.time() then nextWatch.toast = previous.toast end
		for _, entry in previous.seen do history[entry.url] = entry end
	end
	for _, pr in prs.nodes do
		local prior = history[pr.url]
		history[pr.url] = nil
		local current: History = { url = pr.url, issues = {}, replies = {}, pendingReplies = {} }
		table.insert(nextWatch.seen, current)
		local head = pr.commits.nodes[1]
		local rollup = head and head.commit.statusCheckRollup
		local checks = rollup and rollup.state
		local label = `{pr.repository.nameWithOwner}#{pr.number}`
		local function flag(issue: string, reason: string)
			local delivered = prior ~= nil and prior.issues[issue] == true
			current.issues[issue] = delivered
			if not delivered then nextWatch.pending[`{label}: {reason}`] = true end
		end
		if pr.reviewDecision == "CHANGES_REQUESTED" then flag("review", "changes requested") end
		if pr.mergeable == "CONFLICTING" then
			flag("conflict", "merge conflict")
		elseif pr.mergeable == "UNKNOWN" and prior and prior.issues.conflict then
			current.issues.conflict = true
		end
		if checks == "FAILURE" or checks == "ERROR" then flag("ci", "checks failed") end
		local unresolved = 0
		for _, thread in pr.reviewThreads.nodes do
			-- An outdated diff can still have unresolved review requests.
			if not thread.isResolved then
				unresolved += 1
				local last = thread.comments.nodes[1]
				-- A thread ending in our own comment is not awaiting a reply
				-- from us, even if we didn't see the preceding notification.
				if last and last.viewerDidAuthor then last = nil end
				-- Compare to what we delivered, not just what we saw. A
				-- deleted reply can uncover an already announced comment.
				local id = thread.id
				local ack = prior and prior.replies[id]
				if ack then current.replies[id] = ack end
				if last and (not ack or last.createdAt > ack.createdAt) then
					current.pendingReplies[id] = { ids = { [last.id] = true }, createdAt = last.createdAt }
				elseif last and ack and last.createdAt == ack.createdAt and not ack.ids[last.id] then
					local ids = table.clone(ack.ids)
					ids[last.id] = true
					current.pendingReplies[id] = { ids = ids, createdAt = last.createdAt }
				end
				if current.pendingReplies[id] then nextWatch.pending[`{label}: unresolved feedback`] = true end
			end
		end
		table.insert(nextWatch.pulls, {
			url = pr.url, repo = pr.repository.nameWithOwner, number = pr.number, title = pr.title,
			draft = pr.isDraft, review = pr.reviewDecision, mergeable = pr.mergeable, checks = checks,
			unresolved = unresolved, partial = pr.reviewThreads.totalCount > #pr.reviewThreads.nodes,
		})
	end
	-- A PR falling off the first page isn't a resolution. Keep one more
	-- page of recent history, but never announce off-page pending alerts.
	if prs.totalCount > #prs.nodes then
		for _, entry in previous.seen do
			if #nextWatch.seen >= 100 then break end
			if history[entry.url] then table.insert(nextWatch.seen, entry) end
		end
	end
	return nextWatch
end

local function pending(w: Watch): boolean
	return not w.poll and (w.reportFailure == true or (not w.problem and next(w.pending) ~= nil))
end

local function cancelRetry()
	if retry then retry:cancel() end
	retry, retryToken = nil, nil
end

-- Don't consume a notice just to signal it: there may be no windows.
-- Only an actual claim needs a deadline. A replacement worker can resume
-- that deadline from storage if the original worker or window closed.
local function offer(w: Watch)
	if not pending(w) then return end
	local lease = w.lease
	local now = os.time()
	if not lease or lease.expires <= now then
		tern.wake_windows()
		return
	end
	if retryToken == lease.token then return end
	cancelRetry()
	local token = lease.token
	retryToken = token
	retry = tern.timer((lease.expires - now) * 1000, function()
		if retryToken ~= token then return end
		retry, retryToken = nil, nil
		local latest = currentWatch()
		if latest and latest.lease and latest.lease.token == token then offer(latest) end
	end)
end

local function poll()
	-- A daemon-free window may have enabled the watch since our last
	-- check and closed. Every host can take over once the poll is due.
	local delay = EVERY
	local function reserve(): number?
		local w = currentWatch()
		if not w then return nil end
		local now = os.time()
		-- Give delivery and the foreground window's fallback toast time
		-- to finish before replacing this snapshot. claim() in turn waits
		-- for an in-flight poll to finish.
		local due = math.max(w.due, if w.lease then w.lease.expires else 0, if w.toast then w.toast.expires else 0)
		if due > now then
			delay = due - now
			offer(w)
			return nil
		end
		local token = math.random(1, 2147483647)
		w.poll, w.due = token, now + EVERY
		save(w)
		return token
	end
	-- Arm the next check before touching storage. Even if the store is
	-- temporarily unavailable the host must not lose its only timer.
	local nextCheck = tern.timer(EVERY * 1000, poll)
	timer = nextCheck
	local token = if currentWatch() then tern.kv.locked(reserve) else nil
	if delay ~= EVERY then
		nextCheck:cancel()
		timer = tern.timer(delay * 1000, poll)
	end
	if not token then return end
	local function apply(result: ProcessResult?)
		local latest = currentWatch()
		if not latest or latest.poll ~= token then return end
		latest.poll = nil
		latest.lease = nil
		local ok, response = pcall(tern.json.decode, if result then result.stdout else "")
		if result and result.status == 0 and ok and type(response) == "table"
			and not response.errors and response.data and response.data.viewer then
			latest = snapshot(response.data.viewer, latest)
		elseif not latest.problem then
			latest.problem = "GitHub unavailable. Check gh auth status. Last successful results may be stale."
			latest.reportFailure = true
		end
		save(latest)
		offer(latest)
	end
	local function finish(result: ProcessResult?)
		tern.kv.locked(function() apply(result) end)
	end
	local ok = pcall(tern.process.run, { "gh", "api", "graphql", "-f", "query=" .. QUERY }, {
		timeout_ms = 30000, env = { GH_PROMPT_DISABLED = "1" },
	}, finish)
	if not ok then finish(nil) end
end

function M.enable(enabled: boolean)
	tern.kv.locked(function()
		if not enabled then
			local w = currentWatch()
			save(nil)
			cancelRetry()
			-- Retire validations already on the way to a desktop.
			if w and (w.lease or w.toast) then tern.wake_windows() end
		elseif not currentWatch() then
			save({ due = 0, pulls = tern.json.array(), seen = tern.json.array(), pending = {} })
		end
	end)
	if timer then timer:cancel() end
	poll()
end

function M.brief(): any
	local w = currentWatch()
	if not w then return { enabled = false } end
	return {
		enabled = true, login = w.login, fetched = w.fetched, problem = w.problem,
		total = w.total, pulls = w.pulls,
	}
end

-- Keep pending alerts until a desktop confirms delivery. If it closes
-- before answering, another window can take over when the lease expires.
local function claim(): number?
	local w = currentWatch()
	if not w or not pending(w) then return nil end
	local now = os.time()
	if w.lease and now < w.lease.expires then
		offer(w)
		return nil
	end
	local title, body
	if w.reportFailure then
		title, body = "PR monitoring unavailable", w.problem
	else
		local reasons = {}
		for reason in w.pending do table.insert(reasons, reason) end
		table.sort(reasons)
		title = "Pull requests need attention"
		body = reasons[1] .. (if #reasons > 1 then ` and {#reasons - 1} more` else "")
	end
	local token = math.random(1, 2147483647)
	w.lease = { token = token, expires = now + 30, title = title, body = body }
	save(w)
	offer(w)
	return token
end

function M.alerts(): any
	local w = currentWatch()
	if not w then return {} end
	local result: any = {}
	local now = os.time()
	if w.toast and now < w.toast.expires then result.toast = w.toast.token end
	if w.lease and now < w.lease.expires then
		offer(w)
	elseif pending(w) then
		result.notice = tern.kv.locked(claim)
	end
	return result
end

-- Keep the disk read off the UI thread. A stop or a newer lease may
-- have won while the original claim was in transit.
function M.validate(notice: number?, toast: number?): any
	local w = currentWatch()
	if not w then return {} end
	local now = os.time()
	return {
		notice = if w.lease and w.lease.token == notice and now < w.lease.expires then w.lease else nil,
		toast = if w.toast and w.toast.token == toast and now < w.toast.expires then w.toast else nil,
	}
end

local function delivered(token: number, posted: boolean): any
	local w = currentWatch()
	if not w or not w.lease or token ~= w.lease.token then return {} end
	local notice = w.lease
	w.lease = nil
	if w.reportFailure then
		w.reportFailure = nil
	else
		-- The visible PRs lead the history; off-page threads weren't announced.
		for i = 1, #w.pulls do
			local entry = w.seen[i]
			for issue in entry.issues do entry.issues[issue] = true end
			for id, reply in entry.pendingReplies do entry.replies[id] = reply end
			entry.pendingReplies = {}
		end
		w.pending = {}
	end
	if not posted then
		notice.sent = os.time()
		notice.expires = os.time() + 60
		w.toast = notice
	end
	save(w)
	cancelRetry()
	if not posted then tern.wake_windows() end
	return {}
end

function M.delivered(token: number, posted: boolean): any
	return tern.kv.locked(function() return delivered(token, posted) end)
end

-- A storage failure must not abort module loading and discard the timer.
timer = tern.timer(1, poll)
return M
