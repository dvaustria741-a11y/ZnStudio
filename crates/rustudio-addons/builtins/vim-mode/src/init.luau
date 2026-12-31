-- Built-in RusTudio Vim Mode addon (`rustudio.vim-mode`).
-- Commands use Vim's inclusive character positions; host edits use half-open byte ranges.

local M = {}

local mode = "normal" -- "normal" | "insert" | "visual" | "visual_line"
local pending_op: string? = nil
local count_str = ""
local operator_count: number? = nil
local prefix = ""
local last_find, last_search
local goal_column, goal_position
local last_change, inserting
local active_script
local visual_head = 0
local visual_anchor = 0
local native_selection = false
local selected_all = false
local registers = {}
local register_name
local unnamed_local = false
local last_visual, last_insert = {}, {}

local MODE_COLORS = {
	normal = "#89b4fa",
	insert = "#a6e3a1",
	visual = "#cba6f7",
	visual_line = "#fab387",
}

local MODE_LABELS = {
	normal = "NORMAL",
	insert = "INSERT",
	visual = "VISUAL",
	visual_line = "V-LINE",
}

local function status_table()
	local label = MODE_LABELS[mode] or "NORMAL"
	local suffix = (operator_count and tostring(operator_count) or "") .. (pending_op or "") .. count_str .. prefix
	if register_name then suffix = '"' .. register_name .. suffix end
	if suffix ~= "" then
		label = label .. "  " .. suffix
	end
	return {
		text = label,
		color = MODE_COLORS[mode] or "#89b4fa",
	}
end

local function cursor_style_for_mode(): string
	if mode == "insert" then
		return "line"
	end
	return "block"
end

local function clear_pending()
	register_name = nil
	operator_count = nil
	prefix = ""
	pending_op = nil
	count_str = ""
end

local function count()
	if not operator_count and count_str == "" then return nil end
	return math.min(500, (operator_count or 1) * (tonumber(count_str) or 1))
end

local function clamp(n: number, lo: number, hi: number): number
	if n < lo then
		return lo
	end
	if n > hi then
		return hi
	end
	return n
end

-- 0-based byte helpers --------------------------------------------------

local function is_char_boundary(src: string, p: number): boolean
	if p < 0 or p > #src then return false end
	local b = string.byte(src, p + 1)
	return not b or b < 128 or b >= 192
end

-- Editor positions are byte offsets; motions and counts are characters.
local function step(src: string, p: number, n: number): number
	local dir = if n < 0 then -1 else 1
	for _ = 1, math.abs(n) do
		if (dir < 0 and p == 0) or (dir > 0 and p == #src) then break end
		repeat
			p += dir
			local b = string.byte(src, p + 1)
		until not b or b < 128 or b >= 192
	end
	return p
end

local function line_start(src: string, pos: number): number
	local p = clamp(pos, 0, #src)
	while p > 0 do
		if string.byte(src, p) == 10 then -- '\n' at 0-based p-1
			return p
		end
		p -= 1
	end
	return 0
end

local function line_end(src: string, pos: number): number
	local p = clamp(pos, 0, #src)
	local len = #src
	while p < len do
		if string.byte(src, p + 1) == 10 then
			return p
		end
		p += 1
	end
	return len
end

local function first_non_blank(src: string, ls: number, le: number): number
	local p = ls
	while p < le do
		local b = string.byte(src, p + 1)
		if b ~= 32 and b ~= 9 then
			return p
		end
		p += 1
	end
	return ls
end

local function line_indent(src: string, pos: number): string
	local ls = line_start(src, pos)
	local le = line_end(src, pos)
	local nb = first_non_blank(src, ls, le)
	return string.sub(src, ls + 1, nb)
end

local function normal_pos(src, p)
	if (p == #src or string.byte(src, p + 1) == 10) and p > 0 and string.byte(src, p) ~= 10 then
		return step(src, p, -1)
	end
	return p
end

local function class(src, p, big)
	local b = string.byte(src, p + 1)
	if not b or b == 32 or b == 9 or b == 10 or b == 13 then return 0 end
	if big then return 1 end
	if b >= 128 then
		local cp = utf8.codepoint(src, p + 1)
		if cp >= 0x4e00 and cp <= 0x9fff then return 3 end
		if cp >= 0x3040 and cp <= 0x309f then return 4 end
		if cp >= 0x30a0 and cp <= 0x30ff then return 5 end
		return 1
	end
	return if (b >= 48 and b <= 57) or (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or b == 95 then 1 else 2
end

local function run_start(src, p, big)
	local kind = class(src, p, big)
	while p > 0 do
		local prev = step(src, p, -1)
		if string.byte(src, prev + 1) == 10 or class(src, prev, big) ~= kind then break end
		p = prev
	end
	return p
end

local function run_end(src, p, big)
	local kind = class(src, p, big)
	while p < #src and string.byte(src, p + 1) ~= 10 and class(src, p, big) == kind do
		p = step(src, p, 1)
	end
	return p
end

local function empty_line(src, p)
	return (p == 0 or string.byte(src, p) == 10) and (p == #src or string.byte(src, p + 1) == 10)
end

local function word_motion(src, p, key, n, op)
	local big = key == "W" or key == "B" or key == "E" or key == "gE"
	local motion = string.lower(key)
	local change_word = op == "c" and motion == "w" and class(src, p, big) ~= 0
	for i = 1, n do
		if motion == "w" then
			local start = p
			if class(src, p, big) ~= 0 then p = run_end(src, p, big) end
			if change_word and i == n then return p end
			while p < #src and class(src, p, big) == 0 do
				if p > start and (empty_line(src, p) or (op and i == n and string.byte(src, p + 1) == 10)) then break end
				p += 1
			end
		elseif motion == "e" then
			p = step(src, p, 1)
			while p < #src and class(src, p, big) == 0 do p += 1 end
			p = step(src, run_end(src, p, big), -1)
		else
			if motion == "ge" then p = run_start(src, p, big) end
			p = step(src, p, -1)
			while p > 0 and class(src, p, big) == 0 and not empty_line(src, p) do
				p = step(src, p, -1)
			end
			if motion == "b" then p = run_start(src, p, big) end
		end
	end
	return p, if motion == "e" or motion == "ge" then "inclusive" else nil
end

local function move_vertical(src: string, pos: number, delta: number, column: number?): number
	local ls = line_start(src, pos)
	local col = column or utf8.len(src, ls + 1, pos) or 0
	local cur = ls
	if delta > 0 then
		for _ = 1, delta do
			local le = line_end(src, cur)
			if le >= #src then
				break
			end
			cur = le + 1
		end
	elseif delta < 0 then
		for _ = 1, -delta do
			if cur == 0 then
				break
			end
			cur = line_start(src, cur - 1)
		end
	end
	local target_le = line_end(src, cur)
	if col == 0 or target_le == cur then return cur end
	local last = step(src, target_le, -1)
	if col >= target_le - cur then return last end
	return math.min(step(src, cur, col), last)
end

local function goto_line_num(src, n)
	local ls = if n then move_vertical(src, 0, n - 1, 0) else line_start(src, #src)
	return first_non_blank(src, ls, line_end(src, ls))
end

local pairs_open = { ["("] = ")", ["["] = "]", ["{"] = "}", ["<"] = ">" }
local pairs_close = { [")"] = "(", ["]"] = "[", ["}"] = "{", [">"] = "<" }

local function escaped(src, p)
	local i = p
	while i > 0 and string.byte(src, i) == 92 do i -= 1 end
	return (p - i) % 2 == 1
end

local function scan_pair(src, p, dir, open, close)
	local depth, quote = 0, nil
	while p >= 0 and p < #src do
		local ch = string.sub(src, p + 1, p + 1)
		if ch == "\n" then
			quote = nil
		elseif (ch == '"' or ch == "'" or ch == "`") and not escaped(src, p) then
			if not quote then quote = ch elseif quote == ch then quote = nil end
		elseif not quote and (ch == open or ch == close) and not escaped(src, p) then
			if ch == close then
				if depth == 0 then return p end
				depth -= 1
			else
				depth += 1
			end
		end
		p += dir
	end
	return nil
end

local function matching_bracket(src, p)
	while p < #src do
		local c = string.sub(src, p + 1, p + 1)
		if c == "\n" then break end
		if c ~= "<" and c ~= ">" then
			if pairs_open[c] then return scan_pair(src, p + 1, 1, c, pairs_open[c]) end
			if pairs_close[c] then return scan_pair(src, p - 1, -1, c, pairs_close[c]) end
		end
		p += 1
	end
	return nil
end

local function around_space(src, lo, hi)
	local stop = hi
	while string.byte(src, hi + 1) == 32 or string.byte(src, hi + 1) == 9 do hi += 1 end
	if hi == stop then
		while lo > 0 and (string.byte(src, lo) == 32 or string.byte(src, lo) == 9) do lo -= 1 end
	end
	return lo, hi
end

-- ip counts runs of text and blank lines separately; ap takes a separator with each paragraph.
local function paragraph(src, cur, around, n)
	local function blank(ls)
		local p = string.find(src, "[^ \t]", ls + 1)
		return not p or string.byte(src, p) == 10
	end
	local function start_of_run(ls, space)
		while ls > 0 do
			local prev = line_start(src, ls - 1)
			if blank(prev) ~= space then break end
			ls = prev
		end
		return ls
	end
	local ls = line_start(src, cur)
	local space = blank(ls)
	local lo = start_of_run(ls, space)
	local hi = line_end(src, cur)
	local runs = if around then 2 * n else n
	for i = 1, runs do
		while hi < #src and blank(hi + 1) == space do hi = line_end(src, hi + 1) end
		if i == runs then break end
		if hi == #src then
			if not around or space or i ~= runs - 1 then return nil end
			if lo > 0 then lo = start_of_run(line_start(src, lo - 1), true) end
			break
		end
		space = not space
		hi = line_end(src, hi + 1)
	end
	return lo, hi, true
end

local function text_object(src, cur, around, ch, n)
	if ch == "p" then return paragraph(src, cur, around, n) end
	if ch == "w" or ch == "W" then
		local big = ch == "W"
		if cur >= #src or string.byte(src, cur + 1) == 10 then return nil end
		local lo, hi = run_start(src, cur, big), run_end(src, cur, big)
		local space = class(src, cur, big) == 0
		for _ = if space and around then 1 else 2, n do
			if around and class(src, hi, big) == 0 then hi = run_end(src, hi, big) end
			hi = run_end(src, hi, big)
		end
		if around and not space then return around_space(src, lo, hi) end
		return lo, hi
	end
	if ch == '"' or ch == "'" or ch == "`" then
		local left
		local opening = true
		for p = line_start(src, cur), line_end(src, cur) - 1 do
			if string.sub(src, p + 1, p + 1) == ch and not escaped(src, p) then
				if left and (p > cur or (p == cur and not opening)) then
					if around then return around_space(src, left, p + 1) end
					if n == 2 then return left, p + 1 end
					return left + 1, p
				end
				left, opening = p, not opening
			end
		end
		return nil
	end
	local open = if ch == "b" then "(" elseif ch == "B" then "{" else pairs_close[ch] or ch
	local close = pairs_open[open]
	if not close then return nil end
	local left = cur
	if string.sub(src, cur + 1, cur + 1) ~= open then
		left = scan_pair(src, cur - 1, -1, close, open)
		if not left then
			local next_open = string.find(src, open, cur + 1, true)
			if not next_open or next_open > line_end(src, cur) then return nil end
			left = next_open - 1
		end
	end
	for _ = 2, n do
		left = scan_pair(src, left - 1, -1, close, open)
		if not left then return nil end
	end
	local right = scan_pair(src, left + 1, 1, open, close)
	if not right then return nil end
	if around then return left, right + 1 end
	return left + 1, right
end

local function find_char(src, cur, key, arg, n)
	local repeating = key == ";" or key == ","
	if repeating then
		if not last_find then return nil end
		local reverse = key == ","
		key, arg = last_find.key, last_find.arg
		if reverse then key = if key == string.upper(key) then string.lower(key) else string.upper(key) end
	else
		last_find = { key = key, arg = arg }
	end
	local dir = if key == "f" or key == "t" then 1 else -1
	local till = key == "t" or key == "T"
	local p = cur
	if repeating and till and n == 1 then
		p = step(src, p, dir)
		if string.byte(src, p + 1) == 10 then return nil end
	end
	while n > 0 do
		if (dir < 0 and p == 0) or (dir > 0 and p == #src) then return nil end
		p = step(src, p, dir)
		if p >= #src or string.byte(src, p + 1) == 10 then return nil end
		if string.sub(src, p + 1, p + #arg) == arg then n -= 1 end
	end
	if till then p = step(src, p, -dir) end
	return p, if dir == 1 then "inclusive" else nil
end

local function search_word(src, cur, key, n, visual)
	if key == "*" or key == "#" or key == "g*" or key == "g#" then
		local p = cur
		while p < #src and class(src, p, false) == 0 do p += 1 end
		if p == #src then return nil end
		local lo, hi = run_start(src, p, false), run_end(src, p, false)
		last_search = {
			word = string.sub(src, lo + 1, hi), forward = string.sub(key, -1) == "*",
			kind = if #key == 1 then class(src, p, false) else nil,
		}
		cur = lo
	end
	if not last_search then return nil end
	local select_match = key == "gn" or key == "gN"
	local forward = if select_match then key == "gn" else last_search.forward ~= (key == "N")
	local word, kind = last_search.word, last_search.kind
	local function matches(p)
		return string.byte(src, p + 1) == string.byte(word) and string.sub(src, p + 1, p + #word) == word
			and (not kind or ((p == 0 or class(src, step(src, p, -1), false) ~= kind)
				and class(src, p + #word, false) ~= kind))
	end
	local p = cur
	if select_match then
		-- gn includes a match under the cursor, except when extending past its edge.
		while not matches(p) and p > 0 and cur - p + 1 < #word do p = step(src, p, -1) end
		if matches(p) and cur < p + #word then
			if not visual or cur ~= (if forward then step(src, p + #word, -1) else p) then n -= 1 end
		else
			p = cur
		end
	end
	for _ = 1, n do
		local from = p
		repeat
			if forward then
				p = if p == #src then 0 else step(src, p, 1)
			else
				p = if p == 0 then #src else step(src, p, -1)
			end
			if matches(p) then break end
			if p == from then return nil end
		until false
	end
	return p, p + #word
end

local function make_visual_cursor(src: string, cur: number)
	visual_head = cur
	if mode == "visual_line" then
		local lo = math.min(visual_anchor, cur)
		local hi = math.max(visual_anchor, cur)
		local s = line_start(src, lo)
		local e = line_end(src, hi)
		if e < #src then
			e += 1
		end
		if cur >= visual_anchor then
			return { primary = e, secondary = s }
		else
			return { primary = s, secondary = e }
		end
	else
		local lo, hi = math.min(cur, visual_anchor), math.max(cur, visual_anchor)
		local after = step(src, hi, 1)
		if cur < visual_anchor then return { primary = lo, secondary = after } end
		return { primary = after, secondary = lo }
	end
end

local function remember_visual(span)
	last_visual[active_script] = {
		mode = mode, anchor = visual_anchor, head = visual_head,
		lines = if mode == "visual_line" and span then span.lines else nil,
	}
end

local function saved_position(src, pos)
	-- Another edit may have shortened the buffer or put the mark inside a UTF-8 character.
	return (utf8.offset(src, 0, math.min(pos, #src) + 1) or (#src + 1)) - 1
end

local function finish(extra: { [string]: any }?)
	local out: { [string]: any } = {
		consumed = true,
		selecting = mode == "visual" or mode == "visual_line",
		cursor_style = cursor_style_for_mode(),
		status = status_table(),
	}
	if extra then
		for k, v in pairs(extra) do
			out[k] = v
		end
	end
	return out
end

local function comment_lines(src: string, lo: number, hi: number)
	mode = "normal"
	clear_pending()
	local s = line_start(src, lo)
	return finish({
		edits = { { start = s, ["end"] = line_end(src, hi), toggle_comment = true } },
		cursor = first_non_blank(src, s, line_end(src, s)),
	})
end

-- Key event handler -----------------------------------------------------

local function store_register(cmd, text, lines)
	local name = cmd.reg
	if name == "_" or (text == "" and not lines) then return nil end
	local value = { text = text, lines = lines }
	if name and name ~= '"' then
		local lower = string.lower(name)
		local prev = registers[lower]
		if name ~= lower and prev then
			value.lines = prev.lines or lines
			value.text = prev.text .. (if value.lines then "\n" else "") .. text
		end
		registers[lower] = value
	end
	if cmd.op == "y" then
		if not name or name == '"' then registers["0"] = value end
	else
		local small = not lines and not string.find(text, "\n", 1, true)
		if small and not name then registers["-"] = value end
		if not small or string.match(cmd.key, "^[%%nN{}]$") then
			for i = 9, 2, -1 do registers[tostring(i)] = registers[tostring(i - 1)] end
			registers["1"] = value
		end
	end
	registers['"'] = value
	local copy = name == "+" or (not name and not cmd.no_copy and (cmd.op == "y" or cmd.op == "d"))
	unnamed_local = not copy
	if copy then
		return if lines then text .. "\n" else text
	end
	return nil
end

local function read_register(ev, name)
	local explicit_clipboard = name == "+"
	local value = registers[string.lower(name or '"')]
	if (explicit_clipboard or (not name and not unnamed_local)) and ev.read_clipboard then
		local text = ev.read_clipboard(explicit_clipboard)
		if text then
			if value and value.lines and (text == value.text or text == value.text .. "\n") then
				return value.text, true
			end
			if string.sub(text, -1) == "\n" then return string.sub(text, 1, -2), true end
			return text, false
		end
	end
	if not value then return "", false end
	return value.text, value.lines
end

local function motion(src, cur, cmd)
	local k, n, op = cmd.key, cmd.count or 1, cmd.op
	if k == "j" or k == "k" then
		local col = if op then 0 else goal_column or utf8.len(src, line_start(src, cur) + 1, cur)
		local target = move_vertical(src, cur, if k == "j" then n else -n, col)
		if not op then goal_column, goal_position = col, target end
		if op and target == line_start(src, cur) then return nil end
		return target, "line"
	elseif k == "h" then
		return math.max(line_start(src, cur), step(src, cur, -n))
	elseif k == "l" then
		return math.min(line_end(src, cur), step(src, cur, n))
	elseif k == "w" or k == "W" or k == "e" or k == "E" or k == "b" or k == "B" or k == "ge" or k == "gE" then
		return word_motion(src, cur, k, n, op)
	elseif k == "0" then
		return line_start(src, cur)
	elseif k == "^" or k == "+" or k == "-" or k == "_" then
		local delta = if k == "+" then n elseif k == "-" then -n elseif k == "_" then n - 1 else 0
		local ls = move_vertical(src, cur, delta, 0)
		return first_non_blank(src, ls, line_end(src, ls)), if k ~= "^" then "line" else nil
	elseif k == "$" or k == "g_" then
		local ls = move_vertical(src, cur, n - 1, 0)
		if n > 1 and ls == line_start(src, cur) then return nil end
		local p = line_end(src, ls)
		if k == "g_" then
			while p > ls and (string.byte(src, p) == 32 or string.byte(src, p) == 9) do p -= 1 end
			return if p > ls then step(src, p, -1) else ls, "inclusive"
		end
		if op then return p end
		if mode ~= "visual" then p = normal_pos(src, p) end
		goal_column, goal_position = math.huge, p
		return p
	elseif k == "G" or k == "gg" then
		return goto_line_num(src, if k == "gg" then n else cmd.count), "line"
	elseif k == "%" then
		if cmd.count then
			if n > 100 then return nil end
			local lines = 1
			for _ in string.gmatch(src, "\n") do lines += 1 end
			return goto_line_num(src, math.ceil(n * lines / 100)), "line"
		end
		return matching_bracket(src, cur), "inclusive"
	elseif k == "f" or k == "F" or k == "t" or k == "T" or k == ";" or k == "," then
		return find_char(src, cur, k, cmd.arg, n)
	elseif k == "*" or k == "#" or k == "g*" or k == "g#" or k == "n" or k == "N" then
		return (search_word(src, cur, k, n))
	elseif k == "{" or k == "}" then
		local dir = if k == "}" then 1 else -1
		local p = line_start(src, cur)
		for _ = 1, n do
			local blank = empty_line(src, p)
			repeat
				local next_line = move_vertical(src, p, dir, 0)
				if next_line == p then return if dir == 1 then #src else 0 end
				p = next_line
				if not empty_line(src, p) then blank = false end
			until not blank and empty_line(src, p)
		end
		return p
	end
	return nil
end

local function edit(lo, hi, text, cursor, copy)
	return finish({ edits = { { start = lo, ["end"] = hi, text = text } }, cursor = cursor, copy_text = copy })
end

-- Capture the actual insertion on Escape, including completions, pairing and backspaces.
local function begin_insert(src, cmd, lo, hi, before, after)
	local pos = lo + #before
	if cmd.inserted then
		local text = string.rep(before .. cmd.inserted .. after, cmd.copies or 1)
		local end_pos = #text - #after
		local cursor = if end_pos > 0 then lo + step(text, end_pos, -1) else normal_pos(src, lo)
		last_insert[active_script] = lo + end_pos
		if end_pos == 0 and lo > 0 and string.byte(src, lo) ~= 10 then cursor = step(src, lo, -1) end
		return edit(lo, hi, text, cursor)
	end
	mode = "insert"
	local prefix_text = string.sub(src, 1, lo) .. before
	local tail_text = after .. string.sub(src, hi + 1)
	inserting = {
		cmd = cmd,
		start = pos,
		tail = #tail_text,
		prefix = prefix_text,
		tail_text = tail_text,
		before = before,
		after = after,
		changed = hi > lo or before ~= "" or after ~= "",
	}
	if lo == hi and before == "" and after == "" then return finish({ cursor = pos }) end
	return edit(lo, hi, before .. after, pos)
end

local function end_insert(src, cur)
	mode = "normal"
	clear_pending()
	last_insert[active_script] = cur
	local ins = inserting
	inserting = nil
	local cursor = if cur > line_start(src, cur) then step(src, cur, -1) else cur
	if ins then
		local stop = #src - ins.tail
		if cur >= ins.start and cur <= stop
			and is_char_boundary(src, ins.start)
			and is_char_boundary(src, stop)
			and string.sub(src, 1, ins.start) == ins.prefix
			and string.sub(src, stop + 1) == ins.tail_text
		then
			local text = string.sub(src, ins.start + 1, stop)
			if utf8.len(text) ~= nil and (ins.changed or text ~= "") then
				registers["."] = { text = text, lines = false }
				ins.cmd.inserted = text
				last_change = ins.cmd
				if (ins.cmd.copies or 1) > 1 then
					local extra = string.rep(ins.before .. text .. ins.after, ins.cmd.copies - 1)
					local at = stop + #ins.after
					if extra ~= "" and is_char_boundary(src, at) then
						last_insert[active_script] = at + #extra - #ins.after
						return edit(at, at, extra, at + step(extra, #extra - #ins.after, -1))
					end
				end
			end
		end
	end
	return finish({ cursor = cursor })
end

local function indent(src, lo, hi, right, times)
	local lines = string.split(string.sub(src, lo + 1, hi), "\n")
	for i, line in ipairs(lines) do
		if line == "" then continue end
		if right then
			lines[i] = string.rep("\t", times) .. line
		else
			for _ = 1, times do
				if string.byte(line) == 9 then
					line = string.sub(line, 2)
				else
					line = string.gsub(line, "^  ? ? ?", "", 1)
				end
			end
			lines[i] = line
		end
	end
	return edit(lo, hi, table.concat(lines, "\n"), lo + first_non_blank(lines[1], 0, #lines[1]))
end

local function join_lines(src, lo, hi, raw)
	local lines = string.split(string.sub(src, lo + 1, hi), "\n")
	if #lines < 2 then return finish() end
	local pos, len = lo, lo + #lines[1]
	for i = 2, #lines do
		local next_line = lines[i]
		if not raw then
			next_line = string.gsub(next_line, "^[ \t]+", "")
			if next_line ~= "" and string.sub(next_line, 1, 1) ~= ")" and not string.match(lines[i - 1], "%s$") and len > lo then
				next_line = " " .. next_line
			end
		end
		lines[i] = next_line
		pos, len = len, len + #next_line
	end
	return edit(lo, hi, table.concat(lines), pos)
end

local function swap_case(c)
	return if c == string.lower(c) then string.upper(c) else string.lower(c)
end

local function operate(src, cur, cmd, lo, hi, linewise)
	local op = cmd.op
	local visual = mode ~= "normal"
	local all = visual and selected_all and cmd.key == "d" and lo == 0 and hi == #src
	if op == "gc" or op == "<" or op == ">" or op == "J" or op == "gJ" then
		if not linewise then
			hi = line_end(src, if hi > lo then step(src, hi, -1) else lo)
			lo = line_start(src, lo)
		end
		if op == "gc" then return comment_lines(src, lo, hi) end
		mode = "normal"
		if op == ">" or op == "<" then return indent(src, lo, hi, op == ">", cmd.shifts or 1) end
		if line_end(src, lo) == hi and hi < #src then hi = line_end(src, hi + 1) end
		return join_lines(src, lo, hi, op == "gJ")
	end
	mode = "normal"
	local text = string.sub(src, lo + 1, hi)
	if op == "gu" or op == "gU" or op == "g~" then
		local replaced = if op == "gu" then string.lower(text) elseif op == "gU" then string.upper(text) else string.gsub(text, "%a", swap_case)
		return edit(lo, hi, replaced, if cmd.key == "~" and not visual then normal_pos(src, hi) else lo)
	elseif op == "r" then
		local replaced = string.gsub(text, "[^\n\128-\191][\128-\191]*", function() return cmd.arg end)
		return edit(lo, hi, replaced, if visual then lo else lo + step(replaced, #replaced, -1))
	end
	if lo == hi and not linewise and op ~= "c" then return finish() end
	local copy = store_register(cmd, text, linewise)
	if copy and visual and linewise and hi == #src then copy = text end
	if op == "y" then
		return finish({ cursor = if visual then lo elseif linewise then cur else math.min(cur, lo), copy_text = copy })
	end
	if op == "c" then
		local out = begin_insert(src, cmd, lo, hi, if linewise then line_indent(src, lo) else "", "")
		out.copy_text = copy
		return out
	end
	local pos = lo
	if all then
		mode = "insert"
	elseif linewise then
		if hi < #src then
			hi += 1
			pos += #line_indent(src, hi)
		elseif lo > 0 then
			lo -= 1
			pos = first_non_blank(src, line_start(src, lo), lo)
		end
	elseif (hi == #src or string.byte(src, hi + 1) == 10) and lo > line_start(src, lo) then
		pos = step(src, lo, -1)
	end
	return edit(lo, hi, "", pos, copy)
end

local function put(ev, cur, cmd, lo, hi, lines)
	local src, n = ev.source, cmd.count or 1
	local text, linewise = read_register(ev, cmd.reg)
	if text == "" and not linewise then return finish() end
	local after = string.sub(cmd.key, -1) == "p"
	local advance = #cmd.key == 2
	if lo then
		if after then
			store_register({ op = "d", key = "p", no_copy = true }, string.sub(src, lo + 1, hi), lines)
		end
		local line_put = lines or linewise
		local start = if linewise and not lines then lo + 1 else lo
		local last = if line_put then start + (#text + 1) * n - 1 else start + #text * (n - 1) + step(text, #text, -1)
		last_visual[active_script] = { mode = if lines or linewise then "visual_line" else "visual", anchor = start, head = last }
	end
	if lines or linewise then
		local payload = string.rep(if after and not lo then "\n" .. text else text .. "\n", n)
		local ind = first_non_blank(text, 0, line_end(text, 0))
		if lo then
			mode = "normal"
			if not lines then
				return edit(lo, hi, "\n" .. payload, lo + 1 + ind)
			end
			return edit(lo, hi, string.sub(payload, 1, -2), lo + ind)
		end
		if after then
			local le = line_end(src, cur)
			local pos = le + 1 + ind
			if advance then
				pos = if le < #src then le + #payload + 1 else le + 1 + line_start(text, #text) + (n - 1) * (#text + 1)
			end
			return edit(le, le, payload, pos)
		end
		local ls = line_start(src, cur)
		return edit(ls, ls, payload, if advance then ls + #payload else ls + ind)
	end
	mode = "normal"
	local at = lo or (if after then math.min(line_end(src, cur), step(src, cur, 1)) else cur)
	local ins = string.rep(text, n)
	local pos = if string.find(ins, "\n", 1, true) then at else at + step(ins, #ins, -1)
	if advance then
		local next_byte = hi or at
		pos = at + (if next_byte < #src and string.byte(src, next_byte + 1) ~= 10 then #ins else step(ins, #ins, -1))
	end
	return edit(at, hi or at, ins, pos)
end

local visual_ops = {
	d = "d", D = "d", x = "d", X = "d", y = "y", Y = "y", c = "c", C = "c", s = "c", S = "c", R = "c",
	u = "gu", U = "gU", ["~"] = "g~", gu = "gu", gU = "gU", ["g~"] = "g~", r = "r", gc = "gc",
	[">"] = ">", ["<"] = "<", J = "J", gJ = "gJ",
}

local function execute(ev, cur, cmd)
	local src, k, n = ev.source, cmd.key, cmd.count or 1
	local visual = mode == "visual" or mode == "visual_line"
	if cmd.span then
		local span = cmd.span
		mode = if span.linewise then "visual_line" else "visual"
		visual = true
		visual_anchor = cur
		cur = if span.lines > 0 then move_vertical(src, cur, span.lines, span.col) else step(src, cur, span.col)
		visual_head = cur
	end
	if k == "gv" and not cmd.op then
		local previous = last_visual[active_script]
		if not previous then return finish() end
		if visual then remember_visual() end
		mode, selected_all = previous.mode, false
		visual_anchor = saved_position(src, previous.anchor)
		local head = saved_position(src, previous.head)
		if previous.lines then
			if head < visual_anchor then
				visual_anchor = move_vertical(src, head, previous.lines, 0)
			else
				head = move_vertical(src, visual_anchor, previous.lines, 0)
			end
		end
		return finish({ cursor = make_visual_cursor(src, head) })
	end
	if k == "gn" or k == "gN" then
		local lo, hi = search_word(src, cur, k, n, visual)
		if not lo then return finish() end
		if cmd.op then return operate(src, cur, cmd, lo, hi, false) end
		local last = step(src, hi, -1)
		if not visual then visual_anchor = if k == "gn" then lo else last end
		mode, selected_all = "visual", false
		return finish({ cursor = make_visual_cursor(src, if k == "gn" then last else lo) })
	end
	if visual and (k == "o" or k == "O") then
		cur, visual_anchor = visual_anchor, cur
		return finish({ cursor = make_visual_cursor(src, cur) })
	elseif not cmd.op and (k == "v" or k == "V") then
		local next_mode = if k == "V" then "visual_line" else "visual"
		if mode == next_mode then
			remember_visual()
			mode = "normal"
			return finish({ cursor = normal_pos(src, cur) })
		end
		if not visual then visual_anchor = cur end
		selected_all = false
		mode = next_mode
		return finish({ cursor = make_visual_cursor(src, cur) })
	end
	if visual and (visual_ops[k] or k == "p" or k == "P") then
		local lo, last = math.min(cur, visual_anchor), math.max(cur, visual_anchor)
		local lines = mode == "visual_line" or string.match(k, "^[DXCYRS]$") ~= nil
		local hi = step(src, last, 1)
		if lines then lo, hi = line_start(src, lo), line_end(src, last) end
		if not cmd.span then
			local breaks = 0
			for _ in string.gmatch(string.sub(src, lo + 1, hi), "\n") do breaks += 1 end
			local start = if breaks > 0 then line_start(src, last) else lo
			cmd.span = { linewise = lines, lines = breaks, col = if lines then 0 else utf8.len(src, start + 1, last) }
		end
		remember_visual(cmd.span)
		if k == "p" or k == "P" then return put(ev, cur, cmd, lo, hi, lines) end
		cmd.op, cmd.no_copy, cmd.shifts = visual_ops[k], k == "x" or k == "X", n
		return operate(src, cur, cmd, lo, hi, lines)
	end
	if (visual or cmd.op) and (k == "i" or k == "a") then
		local lo, hi, lines = text_object(src, cur, k == "a", cmd.arg, n)
		if not lo then return finish() end
		if visual then
			if hi == lo and not lines then return finish() end
			mode, visual_anchor, selected_all = if lines then "visual_line" else "visual", lo, false
			local head = if lines then line_start(src, hi) else step(src, hi, -1)
			return finish({ cursor = make_visual_cursor(src, head) })
		end
		return operate(src, cur, cmd, lo, hi, lines == true)
	end
	if not visual and not cmd.op then
		if k == "u" or k == "U" then return finish({ history = -n }) end
		if k == "/" then return finish({ open_find = true }) end
		if k == ":" then return finish({ open_vim_command = true }) end
		if k == "p" or k == "P" or k == "gp" or k == "gP" then return put(ev, cur, cmd) end
		if k == "i" or k == "I" or k == "gI" or k == "gi" or k == "a" or k == "A" or k == "o" or k == "O" then
			local ls, le = line_start(src, cur), line_end(src, cur)
			cmd.copies = n
			if k == "gI" then return begin_insert(src, cmd, ls, ls, "", "") end
			if k == "gi" then
				local at = saved_position(src, last_insert[active_script] or cur)
				return begin_insert(src, cmd, at, at, "", "")
			end
			if k == "o" then return begin_insert(src, cmd, le, le, "\n" .. line_indent(src, cur), "") end
			if k == "O" then return begin_insert(src, cmd, ls, ls, line_indent(src, cur), "\n") end
			local at = if k == "I" then first_non_blank(src, ls, le) elseif k == "A" then le elseif k == "a" then math.min(le, step(src, cur, 1)) else cur
			return begin_insert(src, cmd, at, at, "", "")
		end
		if k == "r" or k == "~" then
			local stop = math.min(line_end(src, cur), step(src, cur, n))
			if stop == cur or (k == "r" and utf8.len(src, cur + 1, stop) ~= n) then return finish() end
			local op = if k == "r" then "r" else "g~"
			return operate(src, cur, { key = k, op = op, arg = cmd.arg }, cur, stop, false)
		end
		if k == "x" or k == "X" or k == "s" then
			cmd.op, cmd.no_copy = if k == "s" then "c" else "d", true
			k = if k == "X" then "h" else "l"
		elseif k == "D" or k == "C" then
			cmd.op, k = string.lower(k), "$"
		elseif k == "S" or k == "Y" or k == "J" or k == "gJ" then
			cmd.op, k = if k == "S" then "c" elseif k == "Y" then "y" else k, "_"
		end
		cmd.key = k
	end
	if cmd.op then
		local doubled = k == cmd.op or (cmd.op == "gc" and k == "c") or (string.sub(cmd.op, 1, 1) == "g" and k == string.sub(cmd.op, 2))
		if doubled then cmd.key = "_" end
	end
	local target, kind = motion(src, cur, cmd)
	if not target then return finish() end
	if not cmd.op then
		if k ~= "$" or mode ~= "visual" then target = normal_pos(src, target) end
		return finish({ cursor = if visual then make_visual_cursor(src, target) else target })
	end
	local lo, hi = math.min(cur, target), math.max(cur, target)
	if kind == "line" then
		return operate(src, cur, cmd, line_start(src, lo), line_end(src, hi), true)
	elseif kind == "inclusive" then
		hi = step(src, hi, 1)
	elseif hi > lo and string.byte(src, hi) == 10 and k ~= "w" and k ~= "W" then
		if lo <= first_non_blank(src, line_start(src, lo), line_end(src, lo)) then
			return operate(src, cur, cmd, line_start(src, lo), hi - 1, true)
		end
		hi -= 1
	end
	return operate(src, cur, cmd, lo, hi, false)
end

local operators = { d = true, c = true, y = true, gc = true, gu = true, gU = true, ["g~"] = true, [">"] = true, ["<"] = true }
local keys = {
	ArrowLeft = "h", Backspace = "h", ArrowRight = "l", ArrowUp = "k",
	ArrowDown = "j", Enter = "+", Home = "0", End = "$", Delete = "x",
}

local function handle_key(ev)
	local src: string = ev.source or ""
	local cur: number = ev.cursor or 0
	local len = #src
	if active_script ~= ev.script_id then
		active_script, inserting, goal_column = ev.script_id, nil, nil
		clear_pending()
		if mode ~= "insert" then mode = "normal" end
	end
	if ev.kind == "key" and ev.key == "A" and (ev.ctrl or ev.command) and not ev.shift and not ev.alt then
		clear_pending()
		inserting, goal_column = nil, nil
		native_selection = false
		if len == 0 then return finish() end
		selected_all = true
		mode = "visual_line"
		visual_anchor = 0
		return finish({ cursor = make_visual_cursor(src, step(src, len, -1)) })
	end

	local sync_selection = ev.key == "MouseSelection" or ev.key == "HistorySelection"
	if sync_selection then
		clear_pending()
		inserting, goal_column = nil, nil
		selected_all = ev.key == "HistorySelection" and math.abs(cur - ev.anchor) == len
		mode = if selected_all then "visual_line" else "visual"
		native_selection = true
	end

	if mode == "visual" or mode == "visual_line" then
		-- Native selections have an exclusive end; Vim's head is inclusive.
		if native_selection then
			native_selection = false
			if cur == ev.anchor then
				mode = "normal"
				visual_head = cur
			else
				visual_anchor = if cur < ev.anchor then step(src, ev.anchor, -1) else ev.anchor
				visual_head = if cur > ev.anchor then step(src, cur, -1) else cur
			end
		end
		cur = math.min(visual_head, len)
	end
	if sync_selection then return finish() end

	-- Always allow Esc or Ctrl+[ to exit Insert/Visual back to Normal.
	if ev.kind == "key" and (ev.key == "Escape" or (ev.ctrl and ev.key == "OpenBracket")) then
		if mode == "insert" then
			if prefix == '"' then
				clear_pending()
				return finish()
			end
			goal_column = nil
			return end_insert(src, cur)
		elseif mode == "visual" or mode == "visual_line" then
			remember_visual()
			mode = "normal"
			clear_pending()
			return finish({ cursor = normal_pos(src, cur) })
		elseif pending_op or register_name or prefix ~= "" or count_str ~= "" then
			clear_pending()
			return finish()
		end
		return nil
	end

	-- In Insert mode, let RusTudio handle all normal typing & shortcuts.
	if mode == "insert" then
		if ev.kind == "key" and ev.ctrl and ev.key == "R" and not ev.alt and not ev.shift then
			prefix = '"'
			return finish()
		end
		if prefix == '"' then
			clear_pending()
			if ev.kind == "text" then
				local text, lines = read_register(ev, ev.text)
				if lines then text ..= "\n" end
				if text == "" then return finish() end
				return edit(cur, cur, text, cur + #text)
			end
			return finish({ consumed = false })
		end
		return nil
	end

	if mode == "normal" and ev.kind == "key" and ev.ctrl and ev.key == "R" and not ev.alt and not ev.shift then
		local n = count() or 1
		clear_pending()
		return finish({ history = n })
	end

	if ev.shift and (ev.key == "ArrowLeft" or ev.key == "ArrowRight" or ev.key == "ArrowUp" or ev.key == "ArrowDown") then
		clear_pending()
		goal_column = nil
		native_selection = mode == "visual" or mode == "visual_line"
		return nil
	end

	-- Let Ctrl/Cmd shortcuts (Ctrl+C, Ctrl+V, Ctrl+Z, Ctrl+F, Ctrl+Shift+P, etc.) pass through!
	if ev.ctrl or ev.alt or ev.command then
		return nil
	end

	local ch = if ev.kind == "key" then keys[ev.key] else ev.text
	if not ch then return nil end
	if utf8.len(ch) ~= 1 then return finish() end
	local arg
	if prefix == '"' then
		prefix = ""
		if string.match(ch, '^[%a%d"+_.%-]$') then register_name = ch else clear_pending() end
		return finish()
	elseif prefix ~= "" then
		if prefix == "g" then ch = "g" .. ch else arg, ch = ch, prefix end
		prefix = ""
	elseif string.match(ch, "^%d$") and (ch ~= "0" or count_str ~= "") then
		if #count_str < 4 then count_str ..= ch end
		return finish()
	elseif (ch == '"' and not pending_op) or ch == "g" or ch == "f" or ch == "F" or ch == "t" or ch == "T" or ch == "r"
		or ((ch == "i" or ch == "a") and (pending_op or mode ~= "normal")) then
		prefix = ch
		return finish()
	end
	if not pending_op and mode == "normal" and operators[ch] then
		operator_count = count()
		count_str, pending_op = "", ch
		return finish()
	end
	if (ch ~= "j" and ch ~= "k") or cur ~= goal_position or pending_op then goal_column = nil end
	local cmd = { key = ch, op = pending_op, arg = arg, count = count(), reg = register_name }
	clear_pending()
	if cmd.reg == "." and ch ~= "p" and ch ~= "P" and ch ~= "gp" and ch ~= "gP" then return finish() end
	if ch == "." and mode == "normal" and not cmd.op then
		if not last_change then return finish() end
		local override = cmd.count
		cmd = table.clone(last_change)
		if override then cmd.count = override end
	end
	local out = execute(ev, cur, cmd)
	if out.edits and mode == "normal" then last_change = cmd end
	return out
end

function M.activate()
	mode = "normal"
	unnamed_local = false
	clear_pending()
	rustudio.editor.set_cursor_style("block")
	rustudio.editor.set_status("NORMAL", MODE_COLORS.normal)
	rustudio.editor.on_key(handle_key)

	local function toggle_vim_mode()
		if mode == "insert" then
			mode = "normal"
			clear_pending()
			inserting = nil
		else
			mode = "insert"
			clear_pending()
		end
		rustudio.editor.set_cursor_style(cursor_style_for_mode())
		local st = status_table()
		rustudio.editor.set_status(st.text, st.color)
		if rustudio.has_capability("ui") then
			rustudio.ribbon.set_button_state("vim_toggle", {
				active = (mode ~= "insert"),
				label = if mode == "insert" then "Vim: Ins" else "Vim Mode",
			})
		end
	end

	rustudio.commands.register("toggle_mode", {
		title = "Vim: Toggle Normal / Insert Mode",
		category = "Vim Mode",
		description = "Switch between Vim Normal mode and Insert mode in the Script Editor",
	}, toggle_vim_mode)

	if rustudio.has_capability("ui") then
		rustudio.ribbon.register_button("vim_toggle", {
			label = "Vim Mode",
			icon = "keyboard",
			tab = "script",
			color = "#89b4fa",
			active = true,
			tooltip = "Toggle Vim Normal / Insert Mode",
		}, toggle_vim_mode)
	end
end

function M.deactivate()
	rustudio.editor.on_key(nil)
	rustudio.editor.set_cursor_style("line")
	rustudio.editor.set_status(nil)
end

return M
