from skynet.commands import Command, LineParser, Rejected, parse_all, parse_line


def cmd(line, **kw):
    p = parse_line(line, **kw)
    assert isinstance(p, Command), p
    return p


def test_numeric_bounds():
    for prefix in ("wait ", "click 0 0 x", "task activate ", "scroll 0 0 0 "):
        assert isinstance(parse_line(prefix + "9" * 5000), Rejected)
    assert cmd("move 2.5 3.5").args == {"x": 2, "y": 4}


def test_cut_off_quoted_text_is_rejected():
    for line in ('type "rm -rf ~/Doc', 'say "half', "type 'x", 'type "', 'done "all good', 'task add "x'):
        p = parse_line(line)
        assert isinstance(p, Rejected) and "unterminated" in p.reason, line
    assert cmd(r'type "say \"hi\""').args == {"text": 'say "hi"'}
    assert cmd("say 'it's fine'").args == {"text": "it's fine"}
    assert cmd("say don't stop").args == {"text": "don't stop"}


def test_basic_verbs():
    assert cmd("move 10 20").args == {"x": 10, "y": 20}
    assert cmd("click 5 6").args == {"x": 5, "y": 6, "button": "left", "count": 1}
    assert cmd("click 5 6 right x2").args == {"x": 5, "y": 6, "button": "right", "count": 2}
    assert cmd("double 1 2").verb == "double"
    assert cmd("drag 1 2 3 4").args == {"x1": 1, "y1": 2, "x2": 3, "y2": 4}
    assert cmd("scroll 100 200 0 300").args == {"x": 100, "y": 200, "dx": 0, "dy": 300}
    assert cmd('type "hello world"').args == {"text": "hello world"}
    assert cmd("press cmd+shift+t").args == {"keys": ["cmd", "shift", "t"]}
    assert cmd("press Enter").args == {"keys": ["return"]}
    assert cmd("hold shift").args == {"key": "shift", "modifier": True}
    assert cmd("release shift").args["key"] == "shift"
    assert cmd("wait 250").args == {"ms": 250}
    assert cmd("inspect 1 2 30 40").args == {"x": 1, "y": 2, "w": 30, "h": 40}
    assert cmd('say "on it"').args == {"text": "on it"}
    assert cmd('done "searched"').args == {"text": "searched"}
    assert cmd('note "remember"').args == {"text": "remember"}
    assert cmd('task add "buy milk"').args == {"op": "add", "text": "buy milk"}
    assert cmd("task activate 3").args == {"op": "activate", "id": 3}
    assert cmd("task done 3").args == {"op": "done", "id": 3}


def test_lenient_forms():
    assert cmd("- click 10, 20").args["x"] == 10
    assert cmd("1. click(10, 20)").args["y"] == 20
    assert cmd("`press cmd+l`").args["keys"] == ["cmd", "l"]
    assert cmd("click 10.6 20.2").args == {"x": 11, "y": 20, "button": "left", "count": 1}
    assert cmd("type “smart quotes”").args["text"] == "smart quotes"
    assert cmd('type "line\\nbreak \\"q\\""').args["text"] == 'line\nbreak "q"'
    assert cmd("press cmd + l").args["keys"] == ["cmd", "l"]
    assert cmd("hotkey cmd+t").verb == "press"
    assert cmd("doubleclick 3 4").verb == "double"


def test_prose_is_ignored():
    assert parse_line("I will open the browser now.") is None
    assert parse_line("Move the mouse to the search box") is None
    assert parse_line("Type the query into the box") is None
    assert parse_line("") is None
    assert parse_line("# comment") is None


def test_a_line_that_starts_with_a_verb_and_does_not_parse_is_rejected():
    """The planner does not run the lines after a rejected one, so a command
    line that was lost must not pass for a sentence, nor a sentence for a
    lost line."""
    from skynet.brain.loop import lost_verb

    for line, verb in [
        ("click Save", "click"),
        ("click the Save button", "click"),
        ("Click Save", "click"),
        ('Click "Save as"', "click"),
        ("right_click menu", "click"),
        ("double the icon", "double"),
        ("move there", "move"),
        ("focus Search", "focus"),
        ("Focus Search", "focus"),
        ("Open Safari", "open"),
        ("Type hello", "type"),
        ("Click OK", "click"),
        ("Open 3 tabs", "open"),
        ("1. click Save", "click"),
        ("1. Click 99999", "click"),
        ('1. Type "half', "type"),
        ("Double-click Save", "double"),
        ("Press Ctrl+Shift+Foo now", "press"),
        ("Press Page Down twice", "press"),
        ("Press Ctrl+?", "press"),
        ("Press Ctrl+S now.", "press"),
        ("Press Cmd+S to save the file.", "press"),
        ("Press Page Down.", "press"),
        ("Press the Enter key.", "press"),
        ("Press-and-hold Shift", "press"),
        ("press-and-hold Shift", "press"),
        ("1. Press Enter.", "press"),
        ("1. Press Ctrl+S.", "press"),
        ("- Hold Shift.", "hold"),
        ('Click "Save".', "click"),
        ('1. Click "Save"', "click"),
        ("Click: 10 20", "click"),
        ("Click at 100, 200.", "click"),
        ("1. Click at 100, 200", "click"),
        ("Move to 10 20", "move"),
        ("Drag from 10 10 to 50 50.", "drag"),
        ("Press Cmd+T.", "press"),
        ("press :", "press"),
        ('Type "alice" into the user field', "type"),
        ('Open "Safari" first.', "open"),
        ("Press Ctrl + Foo", "press"),
        ("press Ctrl + Foo", "press"),
    ]:
        p = parse_line(line)
        assert isinstance(p, Rejected) and lost_verb(p) == verb, line
    for line in (
        "Click the Save button to go on.",
        "Double-check the total",
        "double-check the total",
        "Move the mouse to the button",
        "Focus on the search field",
        "Open the settings",
        "Open-source software",
        "Done.",
        "1. Open Chrome",
        "2) Click Save",
        "- Click OK",
        "1. Press Foo",
        "Click Save.",
        "Open Chrome!",
        "Scroll down to the prices.",
        "Click:",
        "press:",
        "Move on",
        "move on to the next step",
        "Double check",
        'Click "Save" to finish',
        "Double-click the icon to open it.",
    ):
        assert parse_line(line) is None, line
    # Rejected, but no line of the plan was lost with it.
    for line in ("Press the Save button", "Press the + button to zoom in"):
        p = parse_line(line)
        assert isinstance(p, Rejected) and lost_verb(p) is None, line


def test_two_word_clicks_and_page_keys():
    for line in ("double-click 10 20", "Double-click 10 20", "Double click 10 20", "doubleclick 10 20"):
        assert cmd(line).verb == "double" and cmd(line).args == {"x": 10, "y": 20}, line
    assert cmd("right-click 3 4").args["button"] == "right"
    for line in ("Click (10, 20)", "Double-click (10, 20)", "move (10 20)"):
        assert cmd(line).args["x"] == 10 and cmd(line).args["y"] == 20, line
    # Only a click or a move is read that way: other words are text.
    for line, text in [
        ("type move (10, 20)", "move (10, 20)"),
        ("type click (10)", "click (10)"),
        ("say click (3, 4)", "click (3, 4)"),
    ]:
        assert cmd(line).args == {"text": text} and cmd(line).raw == line
    held = cmd("Hold page down")
    assert held.args == {"key": "pagedown", "modifier": False} and held.raw == "hold pagedown"
    for line, keys, raw in [
        ("Press Page Down", ["pagedown"], "press pagedown"),
        ("press ctrl + page up", ["control", "pageup"], "press ctrl + pageup"),
    ]:
        p = cmd(line)
        assert p.args == {"keys": keys} and p.raw == raw and p.as_written == line


def test_the_steps_after_a_list_item_that_was_dropped_do_not_run():
    from skynet.brain.loop import lost_verb

    for first in ("1. Click Save", "- Open Chrome", "1) Focus on the field"):
        a, b = parse_all(f'{first}\n2. Type "hello"\n3. Press ctrl + s\n')
        assert isinstance(a, Rejected) and lost_verb(a) == "type", first
        assert isinstance(b, Rejected) and lost_verb(b) == "press" and "earlier step" in b.reason
    for reply in (
        "1. Open Chrome\nclick 10 10\n",  # no item of the list
        "- Double-check the total\n- click 10 10\n",  # no step was dropped
        "1. First, look at the page\n2. click 10 10\n",
        '1. click 10 10\n2. type "x"\n',
        "1. Open Chrome\n2. release all\n",  # letting go always works
    ):
        assert isinstance(parse_all(reply)[0], Command), reply


def test_rejections():
    assert isinstance(parse_line("click 10"), Rejected)
    assert isinstance(parse_line("press cmd+notakey"), Rejected)
    assert isinstance(parse_line("wait 999999"), Rejected)
    assert isinstance(parse_line("click 2000 10", width=1280, height=800), Rejected)
    assert isinstance(parse_line("click 1 2 sideways"), Rejected)
    assert isinstance(parse_line("task activate abc"), Rejected)
    assert isinstance(parse_line('type ""'), Rejected)


def test_incremental_parser_emits_only_complete_lines():
    p = LineParser(width=1280, height=800)
    assert p.feed("click 1") == []
    assert p.feed("0 20\npre") and p.buffer == "pre"
    out = p.feed('ss return\ntype "a')
    assert [c.verb for c in out] == ["press"]
    out = p.feed('b"\n')
    assert out[0].args["text"] == "ab"
    assert p.flush() == []


def test_code_fences_and_flush():
    text = '```\nclick 1 2\npress return\n```\ndone "ok"'
    out = parse_all(text)
    assert [c.verb for c in out] == ["click", "press", "done"]
    assert [c.index for c in out] == [0, 1, 2]
