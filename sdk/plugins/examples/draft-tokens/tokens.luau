--!strict
-- Finds the slash commands and skills a chat draft names, as byte ranges a
-- note takes: 0-based, `to` exclusive.

export type Range = { from: number, to: number }

local M = {}

-- What may stand right before a token, besides the start of the draft.
local BEFORE = "^[%s%(%[{\"']$"
-- What may follow one: closing punctuation, then a space. A `/`, `=` or
-- `.txt` there makes it a path, an assignment or a file name.
local AFTER = "^[%.,;:!%?%)%]}\"'%-]*%s"

-- Top-level directories: `/tmp` alone is a path, not a command.
local ROOTS: { [string]: boolean } = {}
for name in
	string.gmatch(
		"Applications Library System Users Volumes bin boot dev etc home lib lib64 media mnt nix opt private proc root run sbin srv sys tmp usr var",
		"%S+"
	)
do
	ROOTS[name] = true
end

-- Where the backtick run that closes a run of `count` ends, from `at` on.
local function closing(text: string, at: number, count: number): number?
	while true do
		local from, to = string.find(text, "`+", at)
		if from == nil or to == nil then
			return nil
		end
		if to - from + 1 == count then
			return to
		end
		at = to + 1
	end
end

-- `text` with its code spans and fences filled with backticks: nothing in
-- them is a token, and every offset stays.
local function prose(text: string): string
	local out: { string } = {}
	local at = 1
	while true do
		local from, to = string.find(text, "`+", at)
		if from == nil or to == nil then
			table.insert(out, string.sub(text, at))
			return table.concat(out)
		end
		local count = to - from + 1
		-- One still being typed: a fence runs to the end, a span to its line's.
		local line = if count < 3 then string.find(text, "\n", to + 1, true) else nil
		local open = if line then line - 1 else #text
		local stop: number = closing(text, to + 1, count) or open
		table.insert(out, string.sub(text, at, from - 1))
		table.insert(out, string.rep("`", stop - from + 1))
		at = stop + 1
	end
end

-- The commands (`/review`) and skills (`$refactor`, `/skill:tests`) in
-- `draft`, each in order. Prices (`$20`), variables (`$HOME`), paths and code
-- are neither.
function M.find(draft: string): ({ Range }, { Range })
	local commands: { Range } = {}
	local skills: { Range } = {}
	local text = prose(draft) .. "\n"
	local at = 1
	while true do
		local from, to, sigil, name = string.find(text, "([/$])(%a[%w_:%-]*)", at)
		if from == nil or to == nil then
			return commands, skills
		end
		at = to + 1
		local word = string.match(name :: string, "^(.-)[:%-]*$") :: string
		local stop = from + #word
		local free = from == 1 or string.find(string.sub(text, from - 1, from - 1), BEFORE) ~= nil
		if free and string.find(text, AFTER, stop + 1) then
			local range = { from = from - 1, to = stop }
			if sigil == "$" then
				-- All capitals name an environment variable.
				if string.find(word, "%l") then
					table.insert(skills, range)
				end
			elseif string.find(word, "^skill:") then
				table.insert(skills, range)
			elseif not ROOTS[word] then
				table.insert(commands, range)
			end
		end
	end
end

return M
