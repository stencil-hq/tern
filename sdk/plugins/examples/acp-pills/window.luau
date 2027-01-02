--!strict
-- The ACP editor owns the draft. Notes draw over it without handling input.
local INPUT = "dock.composer.editor.line.input"

-- Each note takes up to 16 ranges. Luau string positions are 1-based bytes;
-- notes use the same bytes, but start at zero and exclude the end.
type Batches = { { NoteRange } }

local function mark(batches: Batches, first: number, last: number)
	local batch = batches[#batches]
	if not batch or #batch == 16 then
		batch = {}
		table.insert(batches, batch)
	end
	table.insert(batch, { node = INPUT, from = first - 1, to = last, of = "drawn" })
end

-- Accept sentence punctuation, but not the start of a path or file extension.
local function endsWord(text: string, last: number): boolean
	return last == #text
		or text:find("^[.:]*[%s%)%]}>,;!?'\"]", last + 1) ~= nil
		or text:find("^[.:]+$", last + 1) ~= nil
end

-- A block fence can be indented by up to three spaces.
local function startsLine(text: string, first: number): boolean
	local pos = first - 1
	while pos > 0 and first - pos <= 3 and text:sub(pos, pos) == " " do
		pos -= 1
	end
	return pos == 0 or text:sub(pos, pos) == "\n"
end

local function tokens(text: string): (Batches, Batches)
	local commands: Batches, skills: Batches = {}, {}
	local fence: string? = nil
	local inline: string? = nil
	local at = 1
	while true do
		local first = text:find("[/$`~]", at)
		if not first then
			break
		end
		local sigil = text:sub(first, first)
		at = first + 1
		-- Ignore inline code and fenced blocks, including unfinished ones.
		if sigil == "`" or sigil == "~" then
			local run = text:match(if sigil == "`" then "^`+" else "^~+", first) :: string
			at = first + #run
			if fence then
				-- A closer may be longer, but must be alone on its line.
				if #run >= #fence and sigil == fence:sub(1, 1) and startsLine(text, first)
					and (text:find("^[ \t]*[\r\n]", at) or text:find("^[ \t]*$", at))
				then
					fence = nil
				end
			elseif inline then
				if run == inline then
					inline = nil
				end
			elseif #run >= 3 and startsLine(text, first) then
				fence = run
			elseif sigil == "`" then
				inline = run
			end
			continue
		end
		if fence or inline or (first > 1 and not text:find("^[%s%(%[{<,;:!?'\"]", first - 1)) then
			continue
		end

		-- A drive letter starts a path (C:/tmp), unlike a label (Try:/help).
		if sigil == "/" and first >= 3 and text:find("^%f[%w_]%a:", first - 2) then
			continue
		end

		local _, last = text:find("^/?%$[%w_][%w_%-]*", first)
		if last then
			-- Names can start with a digit, but a price isn't a skill.
			if endsWord(text, last) and text:sub(first, last):find("[%a_]") then
				mark(skills, first, last)
			end
			at = last + 1
			continue
		end

		local _, command = text:find("^/%a[%w_%-]*", first)
		if not command then
			continue
		end
		local _, suffix = text:find("^:[%w_][%w_%-]*", command + 1)
		local finish = suffix or command
		at = finish + 1
		if not endsWord(text, finish) then
			continue
		end
		local skill = text:sub(first, command) == "/skill"
		mark(if skill and suffix then skills else commands, first, finish)
		-- In /skill name, the command and its argument are separate notes.
		if skill and not suffix then
			local _, argEnd, arg = text:find("^[ \t]+([%w_][%w_%-]*)", at)
			if argEnd and arg and endsWord(text, argEnd) then
				mark(skills, argEnd - #arg + 1, argEnd)
			end
		end
	end
	return commands, skills
end

local function paint(cx: WindowCx, pane: number, tone: "info" | "success", batches: Batches, previous: number): number
	for i, ranges in batches do
		cx.session:annotate(pane, {
			id = tone .. i,
			surface = "acp",
			look = "highlight",
			tone = tone,
			ranges = ranges,
		})
	end
	for i = #batches + 1, previous do
		cx.session:unannotate(pane, tone .. i)
	end
	return #batches
end

-- Keep only the pane and the number of annotations to retire.
local active: number? = nil
local commandCount, skillCount = 0, 0

local function clear(cx: WindowCx)
	local pane = active
	if pane and commandCount + skillCount > 0 then
		cx.session:unannotate(pane)
	end
	active = nil
	commandCount, skillCount = 0, 0
end

-- The host coalesces native edits and program replacements after rendering.
-- An empty event means focus left the editable composer.
tern.on("editor_changed", function(ev: EditorChangedEvent, cx: WindowCx)
	local pane, text = ev.pane, ev.text
	if not pane or ev.surface ~= "acp" or ev.node ~= INPUT or not text or not text:find("[/$]") then
		clear(cx)
		return
	end
	if pane ~= active then
		clear(cx)
	end
	active = pane
	local commands, skills = tokens(text)
	commandCount = paint(cx, pane, "info", commands, commandCount)
	skillCount = paint(cx, pane, "success", skills, skillCount)
end)
