--!strict
-- `tern` is a global in every plugin context; no require is needed.

local tokens = require("./tokens")

-- Past this size a draft is a pasted document: looking through it on every
-- key would cost more than the marks are worth.
local MAX_BYTES = 32 * 1024
-- Most ranges one note takes.
local MAX_RANGES = 16

-- The marks on each pane's draft, to leave them alone while they hold.
local marked: { [number]: string } = {}

-- Marks `ranges` of the draft in notes `<kind>-1`, `<kind>-2`, ….
local function mark(cx: WindowCx, ev: DraftChangedEvent, kind: "command" | "skill", ranges: { tokens.Range })
	for first = 1, #ranges, MAX_RANGES do
		local spans: { NoteRange } = {}
		for i = first, math.min(first + MAX_RANGES - 1, #ranges) do
			-- "source": the draft's own bytes, whatever the composer draws
			-- around them (a suggestion, a hidden backtick).
			local span: NoteRange = { node = ev.node, from = ranges[i].from, to = ranges[i].to, of = "source" }
			table.insert(spans, span)
		end
		cx.session:annotate(ev.pane, {
			id = string.format("%s-%d", kind, (first - 1) // MAX_RANGES + 1),
			surface = ev.surface,
			ranges = spans,
			tone = if kind == "command" then "accent" else "neutral",
			-- The full accent is the color of selected text.
			muted = kind == "command",
		})
	end
end

-- What the marks on a draft are, to tell one set from another.
local function key(ev: DraftChangedEvent, commands: { tokens.Range }, skills: { tokens.Range }): string
	local parts = { ev.surface, ev.node }
	for _, range in commands do
		table.insert(parts, string.format("c%d-%d", range.from, range.to))
	end
	for _, range in skills do
		table.insert(parts, string.format("s%d-%d", range.from, range.to))
	end
	return table.concat(parts, " ")
end

tern.on("draft_changed", function(ev: DraftChangedEvent, cx: WindowCx)
	-- omp draws its own skill and command chips.
	if ev.app == "omp" then
		return
	end
	local commands: { tokens.Range }, skills: { tokens.Range } = {}, {}
	if #ev.text <= MAX_BYTES then
		commands, skills = tokens.find(ev.text)
	end
	local now = key(ev, commands, skills)
	if marked[ev.pane] == now then
		return
	end
	marked[ev.pane] = now
	cx.session:unannotate(ev.pane)
	mark(cx, ev, "command", commands)
	mark(cx, ev, "skill", skills)
end)

tern.on("pane_closed", function(ev: PaneLifecycleEvent, _cx: WindowCx)
	marked[ev.pane] = nil
end)
