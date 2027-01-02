--!strict
-- One writer for all windows. Keep priorities until explicitly completed;
-- never copy agent transcripts or prompts into the store.
local reviews = require("./reviews")

type Priority = { id: number, text: string }
type Queue = { serial: number, items: { Priority } }

local function priorities(): Queue
	return tern.kv.get("priorities") or { serial = 0, items = tern.json.array() }
end

local function add(text: string)
	if #text > 1024 or not string.find(text, "%S") then return { error = "Give a priority of 1–1024 bytes." } end
	local trimmed = string.match(text, "^%s*(.-)%s*$") :: string
	local queue = priorities()
	for _, item in queue.items do
		if item.text == trimmed then return item end
	end
	if #queue.items >= 100 then return { error = "Complete an open priority before adding more (limit 100)." } end
	queue.serial += 1
	local item = { id = queue.serial, text = trimmed }
	table.insert(queue.items, item)
	tern.kv.set("priorities", queue)
	return item
end

local function complete(id: number)
	local queue = priorities()
	for i, item in queue.items do
		if item.id == id then
			table.remove(queue.items, i)
			tern.kv.set("priorities", queue)
			return item
		end
	end
	return { error = "No open priority with that id." }
end

-- Ask each window to filter its own chats before replying. Never fall back
-- to a full agent list: that would carry chat text across the daemon relay.
local function query(argv: { string }, done: (any) -> ())
	local ok = pcall(tern.process.run, argv, {
		timeout_ms = 3000,
	}, function(result: ProcessResult)
		local parsed, data = pcall(tern.json.decode, result.stdout)
		done(if result.status == 0 and parsed then data else nil)
	end)
	if not ok then done(nil) end
end

local function brief(ev: HostMessage): any
	local report: any = { priorities = priorities().items, github = reviews.brief(), other = tern.json.array() }
	local here = ev.window
	if not here then return report end -- In-process host; no separate daemon.
	query({ "tern", "inspect", "--windows", "--json", "--window", here }, function(windows)
		if not windows then
			report.scope_error = "Could not list other windows."
			ev:reply(report)
			return
		end
		local own = table.find(windows, here)
		if own then table.remove(windows, own) end
		local remaining = #windows
		if remaining == 0 then ev:reply(report) end
		for _, key in windows do
			query({ "tern", "agents", "--summary", "--json", "--window", key }, function(rows)
				if rows then
					for _, p in rows do
						table.insert(report.other, {
							window = key, host = p.host, pane = p.pane, cwd = p.cwd, state = p.state,
						})
					end
				else
					report.scope_error = "Could not inspect all other windows."
				end
				remaining -= 1
				if remaining == 0 then ev:reply(report) end
			end)
		end
	end)
	return nil
end

tern.on("message", function(ev: HostMessage, _cx: EffectCx): any
	local msg = ev.data
	if msg.op == "brief" then return brief(ev) end
	if msg.op == "add" and type(msg.text) == "string" then
		return tern.kv.locked(function() return add(msg.text) end)
	end
	if msg.op == "complete" and type(msg.id) == "number" then
		return tern.kv.locked(function() return complete(msg.id) end)
	end
	if msg.op == "watch" and type(msg.enabled) == "boolean" then
		reviews.enable(msg.enabled)
		return { enabled = msg.enabled }
	end
	if msg.op == "alerts" then return reviews.alerts() end
	if msg.op == "validate" then return reviews.validate(msg.notice, msg.toast) end
	if msg.op == "delivered" then return reviews.delivered(msg.token, msg.posted) end
	return { error = "Invalid supervisor request." }
end)
