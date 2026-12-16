-- Built-in RusTudio Vim Mode addon (`rustudio.vim-mode`).
-- Demonstrates the Phase 2B `rustudio.editor` API:
--   * `rustudio.editor.on_key(fn)` (modal Normal / Insert / Visual / Visual Line)
--   * `rustudio.editor.set_cursor_style("block" | "line" | "underline")`
--   * `rustudio.editor.set_status(text, color)`
--   * `rustudio.commands.register(...)`

local M = {}

local mode = "normal" -- "normal" | "insert" | "visual" | "visual_line"
local pending_op: string? = nil -- "d" | "c" | "y" | "g" | "r" | "f" | "F" | ">" | "<"
local count_str = ""
local visual_anchor = 0
local register_text = ""
local register_linewise = false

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
	local suffix = count_str .. (pending_op or "")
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
	pending_op = nil
	count_str = ""
end

local function take_count(): number
	local n = tonumber(count_str)
	count_str = ""
	if n and n >= 1 then
		return math.min(n, 500)
	end
	return 1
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

local function is_word_byte(b: number?): boolean
	if not b then
		return false
	end
	return (b >= 48 and b <= 57) or (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or b == 95
end

local function is_space_byte(b: number?): boolean
	return b == 32 or b == 9 or b == 10 or b == 13
end

local function char_class(b: number?): number
	if not b or is_space_byte(b) then
		return 0
	end
	if is_word_byte(b) then
		return 1
	end
	return 2
end

local function next_word_start(src: string, pos: number): number
	local len = #src
	local p = clamp(pos, 0, len)
	if p >= len then
		return len
	end
	local c0 = char_class(string.byte(src, p + 1))
	if c0 ~= 0 then
		while p < len and char_class(string.byte(src, p + 1)) == c0 do
			p += 1
		end
	end
	while p < len and is_space_byte(string.byte(src, p + 1)) do
		p += 1
	end
	return p
end

local function next_word_end(src: string, pos: number): number
	local len = #src
	local p = clamp(pos, 0, len)
	if p >= len then
		return len
	end
	p = math.min(p + 1, len)
	while p < len and is_space_byte(string.byte(src, p + 1)) do
		p += 1
	end
	if p >= len then
		return math.max(0, len - 1)
	end
	local c0 = char_class(string.byte(src, p + 1))
	while p + 1 < len and char_class(string.byte(src, p + 2)) == c0 do
		p += 1
	end
	return p
end

local function prev_word_start(src: string, pos: number): number
	local p = clamp(pos, 0, #src)
	if p == 0 then
		return 0
	end
	p -= 1
	while p > 0 and is_space_byte(string.byte(src, p + 1)) do
		p -= 1
	end
	local c0 = char_class(string.byte(src, p + 1))
	while p > 0 and char_class(string.byte(src, p)) == c0 do
		p -= 1
	end
	return p
end

local function move_vertical(src: string, pos: number, delta: number): number
	local ls = line_start(src, pos)
	local col = pos - ls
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
	local max_col = math.max(0, target_le - cur)
	if mode == "normal" and max_col > 0 then
		max_col -= 1
	end
	return cur + math.min(col, max_col)
end

local function goto_line_num(src: string, target_line: number): number
	if target_line <= 1 then
		return 0
	end
	local ln = 1
	local p = 0
	local len = #src
	while p < len and ln < target_line do
		if string.byte(src, p + 1) == 10 then
			ln += 1
		end
		p += 1
	end
	return first_non_blank(src, p, line_end(src, p))
end

local function matching_bracket(src: string, pos: number): number?
	local len = #src
	if pos >= len then
		return nil
	end
	local open_map = { ["("] = ")", ["["] = "]", ["{"] = "}" }
	local close_map = { [")"] = "(", ["]"] = "[", ["}"] = "{" }
	local ch = string.sub(src, pos + 1, pos + 1)
	if open_map[ch] then
		local target = open_map[ch]
		local depth = 0
		for i = pos, len - 1 do
			local c = string.sub(src, i + 1, i + 1)
			if c == ch then
				depth += 1
			elseif c == target then
				depth -= 1
				if depth == 0 then
					return i
				end
			end
		end
	elseif close_map[ch] then
		local target = close_map[ch]
		local depth = 0
		for i = pos, 0, -1 do
			local c = string.sub(src, i + 1, i + 1)
			if c == ch then
				depth += 1
			elseif c == target then
				depth -= 1
				if depth == 0 then
					return i
				end
			end
		end
	end
	return nil
end

local function make_visual_cursor(src: string, cur: number)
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
		return { primary = cur, secondary = visual_anchor }
	end
end

local function line_span_count(src: string, pos: number, count: number): (number, number)
	local s = line_start(src, pos)
	local cur = s
	for _ = 1, count do
		local le = line_end(src, cur)
		if le < #src then
			cur = le + 1
		else
			cur = le
			break
		end
	end
	-- If deleting the last line and there's a preceding newline, include it so no blank trailing line remains.
	if cur == #src and s > 0 then
		return s - 1, cur
	end
	return s, cur
end

local function finish(extra: { [string]: any }?)
	local out: { [string]: any } = {
		consumed = true,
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

-- Key event handler -----------------------------------------------------

local function handle_key(ev)
	local src: string = ev.source or ""
	local cur: number = ev.cursor or 0
	local len = #src

	-- Always allow Esc or Ctrl+[ to exit Insert/Visual back to Normal.
	if ev.kind == "key" and (ev.key == "Escape" or (ev.ctrl and ev.key == "OpenBracket")) then
		if mode == "insert" then
			mode = "normal"
			clear_pending()
			local ls = line_start(src, cur)
			local next_cur = if cur > ls then cur - 1 else cur
			return finish({ cursor = next_cur })
		elseif mode == "visual" or mode == "visual_line" then
			mode = "normal"
			clear_pending()
			return finish({ cursor = cur })
		elseif pending_op ~= nil or count_str ~= "" then
			clear_pending()
			return finish()
		end
		return nil
	end

	-- In Insert mode, let RusTudio handle all normal typing & shortcuts.
	if mode == "insert" then
		return nil
	end

	-- Let Ctrl/Cmd shortcuts (Ctrl+C, Ctrl+V, Ctrl+Z, Ctrl+F, Ctrl+Shift+P, etc.) pass through!
	if ev.ctrl or ev.alt or ev.command then
		return nil
	end

	-- Arrow keys & navigation keys in Normal/Visual mode.
	if ev.kind == "key" then
		local k = ev.key
		local next_pos: number? = nil
		if k == "ArrowLeft" or k == "Backspace" then
			local n = take_count()
			next_pos = math.max(0, cur - n)
		elseif k == "ArrowRight" then
			local n = take_count()
			next_pos = math.min(len, cur + n)
		elseif k == "ArrowDown" or k == "Enter" then
			local n = take_count()
			next_pos = move_vertical(src, cur, n)
		elseif k == "ArrowUp" then
			local n = take_count()
			next_pos = move_vertical(src, cur, -n)
		elseif k == "Home" then
			clear_pending()
			next_pos = line_start(src, cur)
		elseif k == "End" then
			clear_pending()
			next_pos = line_end(src, cur)
		end
		if next_pos ~= nil then
			if mode == "visual" or mode == "visual_line" then
				return finish({ cursor = make_visual_cursor(src, next_pos) })
			end
			return finish({ cursor = next_pos })
		end
		return nil
	end

	if ev.kind ~= "text" then
		return nil
	end
	local ch: string = ev.text or ""
	if #ch ~= 1 then
		return finish()
	end

	-- Pending character-argument operators: r<ch>, f<ch>, F<ch>
	if pending_op == "r" then
		pending_op = nil
		local n = take_count()
		local le = line_end(src, cur)
		if cur < le then
			local end_p = math.min(cur + n, le)
			local rep = string.rep(ch, end_p - cur)
			return finish({
				edits = { { start = cur, ["end"] = end_p, text = rep } },
				cursor = cur,
			})
		end
		return finish()
	elseif pending_op == "f" or pending_op == "F" then
		local dir = if pending_op == "f" then 1 else -1
		pending_op = nil
		local n = take_count()
		local ls = line_start(src, cur)
		local le = line_end(src, cur)
		local found: number? = nil
		local p = cur
		for _ = 1, n do
			local step_found: number? = nil
			local i = p + dir
			while i >= ls and i < le do
				if string.sub(src, i + 1, i + 1) == ch then
					step_found = i
					break
				end
				i += dir
			end
			if not step_found then
				break
			end
			found = step_found
			p = step_found
		end
		if found ~= nil then
			if mode == "visual" or mode == "visual_line" then
				return finish({ cursor = make_visual_cursor(src, found) })
			end
			return finish({ cursor = found })
		end
		return finish()
	elseif pending_op == "g" then
		pending_op = nil
		if ch == "g" then
			local n = take_count()
			local target = goto_line_num(src, n)
			if mode == "visual" or mode == "visual_line" then
				return finish({ cursor = make_visual_cursor(src, target) })
			end
			return finish({ cursor = target })
		end
		clear_pending()
		return finish()
	elseif pending_op == ">" or pending_op == "<" then
		local op = pending_op
		pending_op = nil
		if ch == op then
			local n = take_count()
			local s = line_start(src, cur)
			local _, e = line_span_count(src, cur, n)
			local block = string.sub(src, s + 1, e)
			local lines = string.split(block, "\n")
			for i = 1, #lines do
				if i == #lines and lines[i] == "" then
					continue
				end
				if op == ">" then
					lines[i] = "\t" .. lines[i]
				else
					if string.sub(lines[i], 1, 1) == "\t" then
						lines[i] = string.sub(lines[i], 2)
					elseif string.sub(lines[i], 1, 4) == "    " then
						lines[i] = string.sub(lines[i], 5)
					end
				end
			end
			local replaced = table.concat(lines, "\n")
			return finish({
				edits = { { start = s, ["end"] = e, text = replaced } },
				cursor = first_non_blank(replaced, 0, #replaced) + s,
			})
		end
		clear_pending()
		return finish()
	end

	-- Numeric count prefix (1-9, or 0 when count already started)
	local b = string.byte(ch, 1)
	if (b >= 49 and b <= 57) or (b == 48 and count_str ~= "") then
		if #count_str < 4 then
			count_str = count_str .. ch
		end
		return finish()
	end

	-- Visual / Visual Line mode operators
	if mode == "visual" or mode == "visual_line" then
		local a = ev.anchor or visual_anchor
		local lo = math.min(a, cur)
		local hi = math.max(a, cur)
		if ch == "d" or ch == "x" or ch == "c" then
			local cut = string.sub(src, lo + 1, hi)
			register_text = cut
			register_linewise = (mode == "visual_line")
			mode = if ch == "c" then "insert" else "normal"
			clear_pending()
			return finish({
				edits = { { start = lo, ["end"] = hi, text = "" } },
				cursor = lo,
			})
		elseif ch == "y" then
			register_text = string.sub(src, lo + 1, hi)
			register_linewise = (mode == "visual_line")
			mode = "normal"
			clear_pending()
			return finish({ cursor = lo })
		elseif ch == "v" and mode == "visual" then
			mode = "normal"
			clear_pending()
			return finish({ cursor = cur })
		elseif ch == "V" and mode == "visual_line" then
			mode = "normal"
			clear_pending()
			return finish({ cursor = cur })
		end
	end

	-- Linewise doubled operators: dd, yy, cc
	if pending_op == "d" or pending_op == "y" or pending_op == "c" then
		local op = pending_op
		pending_op = nil
		if ch == op then
			local n = take_count()
			local s, e = line_span_count(src, cur, n)
			local ls = line_start(src, cur)
			local le = line_end(src, cur)
			register_text = string.sub(src, s + 1, e)
			register_linewise = true
			if op == "y" then
				return finish({ cursor = cur })
			elseif op == "d" then
				return finish({
					edits = { { start = s, ["end"] = e, text = "" } },
					cursor = math.min(s, math.max(0, len - (e - s))),
				})
			elseif op == "c" then
				local ind = line_indent(src, cur)
				mode = "insert"
				return finish({
					edits = { { start = ls, ["end"] = le, text = ind } },
					cursor = ls + #ind,
				})
			end
		end

		-- Operator + motion (dw, db, de, d$, d0, dj, dk, cw, c$, yw, y$, etc.)
		local n = take_count()
		local target: number? = nil
		if ch == "w" then
			local p = cur
			for _ = 1, n do
				p = next_word_start(src, p)
			end
			target = p
		elseif ch == "e" then
			local p = cur
			for _ = 1, n do
				p = next_word_end(src, p)
			end
			target = math.min(len, p + 1)
		elseif ch == "b" then
			local p = cur
			for _ = 1, n do
				p = prev_word_start(src, p)
			end
			target = p
		elseif ch == "$" then
			target = line_end(src, cur)
		elseif ch == "0" then
			target = line_start(src, cur)
		elseif ch == "^" then
			local ls = line_start(src, cur)
			target = first_non_blank(src, ls, line_end(src, cur))
		elseif ch == "j" or ch == "k" then
			local dir = if ch == "j" then n else -n
			local other = move_vertical(src, cur, dir)
			local s = line_start(src, math.min(cur, other))
			local e = line_end(src, math.max(cur, other))
			if e < len then
				e += 1
			end
			register_text = string.sub(src, s + 1, e)
			register_linewise = true
			if op == "y" then
				return finish({ cursor = cur })
			end
			if op == "c" then
				mode = "insert"
			end
			return finish({
				edits = { { start = s, ["end"] = e, text = "" } },
				cursor = s,
			})
		end

		if target ~= nil then
			local lo = math.min(cur, target)
			local hi = math.max(cur, target)
			register_text = string.sub(src, lo + 1, hi)
			register_linewise = false
			if op == "y" then
				return finish({ cursor = cur })
			end
			if op == "c" then
				mode = "insert"
			end
			return finish({
				edits = { { start = lo, ["end"] = hi, text = "" } },
				cursor = lo,
			})
		end
		return finish()
	end

	-- Motions (work in both Normal & Visual modes)
	local motion_target: number? = nil
	if ch == "h" then
		local n = take_count()
		local ls = line_start(src, cur)
		motion_target = math.max(ls, cur - n)
	elseif ch == "l" then
		local n = take_count()
		local le = line_end(src, cur)
		local max_p = if mode == "normal" and le > line_start(src, cur) then le - 1 else le
		motion_target = math.min(max_p, cur + n)
	elseif ch == "j" then
		motion_target = move_vertical(src, cur, take_count())
	elseif ch == "k" then
		motion_target = move_vertical(src, cur, -take_count())
	elseif ch == "w" then
		local p = cur
		for _ = 1, take_count() do
			p = next_word_start(src, p)
		end
		motion_target = p
	elseif ch == "e" then
		local p = cur
		for _ = 1, take_count() do
			p = next_word_end(src, p)
		end
		motion_target = p
	elseif ch == "b" then
		local p = cur
		for _ = 1, take_count() do
			p = prev_word_start(src, p)
		end
		motion_target = p
	elseif ch == "0" then
		clear_pending()
		motion_target = line_start(src, cur)
	elseif ch == "^" then
		clear_pending()
		local ls = line_start(src, cur)
		motion_target = first_non_blank(src, ls, line_end(src, cur))
	elseif ch == "$" then
		clear_pending()
		local le = line_end(src, cur)
		local ls = line_start(src, cur)
		motion_target = if mode == "normal" and le > ls then le - 1 else le
	elseif ch == "G" then
		if count_str ~= "" then
			motion_target = goto_line_num(src, take_count())
		else
			local last_ls = line_start(src, len)
			motion_target = first_non_blank(src, last_ls, len)
		end
	elseif ch == "%" then
		clear_pending()
		motion_target = matching_bracket(src, cur) or cur
	elseif ch == "g" or ch == "f" or ch == "F" then
		pending_op = ch
		return finish()
	end

	if motion_target ~= nil then
		if mode == "visual" or mode == "visual_line" then
			return finish({ cursor = make_visual_cursor(src, motion_target) })
		end
		return finish({ cursor = motion_target })
	end

	-- Normal-mode commands & mode transitions
	if mode == "normal" then
		if ch == "i" then
			clear_pending()
			mode = "insert"
			return finish({ cursor = cur })
		elseif ch == "I" then
			clear_pending()
			mode = "insert"
			local ls = line_start(src, cur)
			return finish({ cursor = first_non_blank(src, ls, line_end(src, cur)) })
		elseif ch == "a" then
			clear_pending()
			mode = "insert"
			local le = line_end(src, cur)
			return finish({ cursor = math.min(le, cur + 1) })
		elseif ch == "A" then
			clear_pending()
			mode = "insert"
			return finish({ cursor = line_end(src, cur) })
		elseif ch == "o" then
			clear_pending()
			mode = "insert"
			local le = line_end(src, cur)
			local ind = line_indent(src, cur)
			local ins = "\n" .. ind
			return finish({
				edits = { { start = le, ["end"] = le, text = ins } },
				cursor = le + #ins,
			})
		elseif ch == "O" then
			clear_pending()
			mode = "insert"
			local ls = line_start(src, cur)
			local ind = line_indent(src, cur)
			local ins = ind .. "\n"
			return finish({
				edits = { { start = ls, ["end"] = ls, text = ins } },
				cursor = ls + #ind,
			})
		elseif ch == "v" then
			clear_pending()
			mode = "visual"
			visual_anchor = cur
			return finish({ cursor = { primary = cur, secondary = cur } })
		elseif ch == "V" then
			clear_pending()
			mode = "visual_line"
			visual_anchor = cur
			return finish({ cursor = make_visual_cursor(src, cur) })
		elseif ch == "x" then
			local n = take_count()
			local le = line_end(src, cur)
			if cur < le then
				local end_p = math.min(cur + n, le)
				register_text = string.sub(src, cur + 1, end_p)
				register_linewise = false
				return finish({
					edits = { { start = cur, ["end"] = end_p, text = "" } },
					cursor = cur,
				})
			end
			return finish()
		elseif ch == "X" then
			local n = take_count()
			local ls = line_start(src, cur)
			if cur > ls then
				local start_p = math.max(ls, cur - n)
				register_text = string.sub(src, start_p + 1, cur)
				register_linewise = false
				return finish({
					edits = { { start = start_p, ["end"] = cur, text = "" } },
					cursor = start_p,
				})
			end
			return finish()
		elseif ch == "s" then
			local n = take_count()
			local le = line_end(src, cur)
			local end_p = math.min(cur + n, le)
			mode = "insert"
			return finish({
				edits = { { start = cur, ["end"] = end_p, text = "" } },
				cursor = cur,
			})
		elseif ch == "S" then
			clear_pending()
			local ls = line_start(src, cur)
			local le = line_end(src, cur)
			local ind = line_indent(src, cur)
			mode = "insert"
			return finish({
				edits = { { start = ls, ["end"] = le, text = ind } },
				cursor = ls + #ind,
			})
		elseif ch == "D" then
			clear_pending()
			local le = line_end(src, cur)
			register_text = string.sub(src, cur + 1, le)
			register_linewise = false
			return finish({
				edits = { { start = cur, ["end"] = le, text = "" } },
				cursor = math.max(line_start(src, cur), cur - 1),
			})
		elseif ch == "C" then
			clear_pending()
			local le = line_end(src, cur)
			register_text = string.sub(src, cur + 1, le)
			register_linewise = false
			mode = "insert"
			return finish({
				edits = { { start = cur, ["end"] = le, text = "" } },
				cursor = cur,
			})
		elseif ch == "Y" then
			local n = take_count()
			local s, e = line_span_count(src, cur, n)
			register_text = string.sub(src, s + 1, e)
			register_linewise = true
			return finish({ cursor = cur })
		elseif ch == "p" or ch == "P" then
			clear_pending()
			if register_text == "" then
				return finish()
			end
			if register_linewise then
				local payload = register_text
				if string.sub(payload, 1, 1) == "\n" then
					payload = string.sub(payload, 2)
				end
				if string.sub(payload, -1) == "\n" then
					payload = string.sub(payload, 1, -2)
				end
				if ch == "p" then
					local le = line_end(src, cur)
					local ins = "\n" .. payload
					return finish({
						edits = { { start = le, ["end"] = le, text = ins } },
						cursor = le + 1,
					})
				else
					local ls = line_start(src, cur)
					local ins = payload .. "\n"
					return finish({
						edits = { { start = ls, ["end"] = ls, text = ins } },
						cursor = ls,
					})
				end
			else
				local le = line_end(src, cur)
				local at = if ch == "p" then math.min(le, cur + 1) else cur
				return finish({
					edits = { { start = at, ["end"] = at, text = register_text } },
					cursor = at + math.max(0, #register_text - 1),
				})
			end
		elseif ch == "J" then
			clear_pending()
			local le = line_end(src, cur)
			if le < len then
				local next_ls = le + 1
				local next_nb = first_non_blank(src, next_ls, line_end(src, next_ls))
				return finish({
					edits = { { start = le, ["end"] = next_nb, text = " " } },
					cursor = le,
				})
			end
			return finish()
		elseif ch == "d" or ch == "c" or ch == "y" or ch == "r" or ch == ">" or ch == "<" then
			pending_op = ch
			return finish()
		elseif ch == "/" then
			clear_pending()
			return finish({ open_find = true })
		end
	end

	-- Consume unrecognized printable characters in Normal/Visual so they don't type into code.
	return finish()
end

function M.activate()
	mode = "normal"
	clear_pending()
	rustudio.editor.set_cursor_style("block")
	rustudio.editor.set_status("NORMAL", MODE_COLORS.normal)
	rustudio.editor.on_key(handle_key)

	local function toggle_vim_mode()
		if mode == "insert" then
			mode = "normal"
			clear_pending()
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
