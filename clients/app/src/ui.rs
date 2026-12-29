//! The app's windows, in Slint: the popover, the confirm pill, the
//! disclosure, Drive mode's consent, Settings, onboarding, History and
//! Memory. One look across them (`Theme`), taken from the Mac app: the
//! orange canopy accent, ink greys, rounded cards, a segmented mode switch
//! and a countdown ring. Light or dark as Settings > Appearance says
//! (System follows Windows); every colour is a `Theme` token, and every text
//! token meets WCAG AA on the surfaces it is drawn on, in both themes.
//!
//! Keyboard: Tab reaches every control (a ring shows where), Space or Enter
//! activates it, arrows move a segmented control or an open picker's
//! list (Enter picks, Esc closes it); Enter is a dialog's default button
//! (never the one that allows Drive) and Esc closes it.

slint::slint! {
    export global Theme {
        in-out property <bool> dark;
        // The SkyNet orange for fills and strokes: dots, rings, the switch.
        out property <color> canopy: root.dark ? rgb(255,114,70) : rgb(255,98,51);
        out property <color> canopy-soft: root.dark ? rgba(255,114,70,0.161) : rgba(255,98,51,0.122);
        // Orange text and links.
        out property <color> canopy-ink: root.dark ? rgb(255,128,88) : rgb(184,54,10);
        // The primary button: its fill (rest, hover, pressed) and its text.
        out property <color> accent: root.dark ? rgb(255,122,80) : rgb(208,64,18);
        out property <color> accent-hover: root.dark ? rgb(255,146,112) : rgb(190,56,14);
        out property <color> accent-pressed: root.dark ? rgb(236,100,58) : rgb(170,48,10);
        out property <color> on-accent: root.dark ? rgb(21,23,28) : rgb(255,255,255);
        // States: fills (dots, the ring) and their text.
        out property <color> hold: root.dark ? rgb(255,187,46) : rgb(242,166,0);
        out property <color> landed: root.dark ? rgb(56,201,139) : rgb(31,169,113);
        out property <color> cutaway: root.dark ? rgb(255,85,119) : rgb(227,54,90);
        out property <color> sky: root.dark ? rgb(126,175,255) : rgb(94,155,255);
        out property <color> hold-ink: root.dark ? rgb(255,196,80) : rgb(150,96,0);
        out property <color> landed-ink: root.dark ? rgb(72,214,152) : rgb(16,124,80);
        out property <color> cutaway-ink: root.dark ? rgb(255,140,162) : rgb(184,28,62);
        out property <color> sky-ink: root.dark ? rgb(140,184,255) : rgb(36,104,214);
        // Text: primary, secondary, tertiary (all AA on every surface).
        out property <color> ink: root.dark ? rgb(243,244,247) : rgb(21,23,28);
        out property <color> ink2: root.dark ? rgb(164,169,181) : rgb(90,96,108);
        out property <color> ink3: root.dark ? rgb(146,152,166) : rgb(104,110,122);
        out property <color> hairline: root.dark ? rgba(255,255,255,0.090) : rgba(21,23,28,0.102);
        out property <color> hairline-strong: root.dark ? rgba(255,255,255,0.161) : rgba(21,23,28,0.161);
        // Field and picker edges, at rest and under the pointer.
        out property <color> control-border: root.dark ? rgba(255,255,255,0.200) : rgba(21,23,28,0.220);
        out property <color> control-border-hover: root.dark ? rgba(255,255,255,0.320) : rgba(21,23,28,0.360);
        // Secondary buttons: rest, hover, pressed (lighter than the dark surface).
        out property <color> button: root.dark ? rgb(46,49,59) : rgb(242,243,245);
        out property <color> button-hover: root.dark ? rgb(54,58,69) : rgb(234,236,240);
        out property <color> button-pressed: root.dark ? rgb(38,41,50) : rgb(226,228,233);
        out property <color> surface: root.dark ? rgb(29,31,38) : rgb(255,255,255);
        out property <color> sunken: root.dark ? rgb(21,23,28) : rgb(242,243,245);
        out property <color> raised: root.dark ? rgb(42,45,54) : rgb(255,255,255);
        out property <color> card: root.dark ? rgba(255,255,255,0.039) : rgba(21,23,28,0.031);
        out property <color> hover: root.dark ? rgba(255,255,255,0.078) : rgba(21,23,28,0.059);
        out property <color> pressed: root.dark ? rgba(255,255,255,0.130) : rgba(21,23,28,0.110);
        out property <color> shadow: root.dark ? rgba(0,0,0,0.400) : rgba(21,23,28,0.122);
        out property <color> shadow-strong: root.dark ? rgba(0,0,0,0.500) : rgba(21,23,28,0.161);
        // The switch: off track (3:1 against the surface) and its knob.
        out property <color> switch-off: root.dark ? rgb(112,118,132) : rgb(138,144,156);
        out property <color> switch-off-hover: root.dark ? rgb(134,140,154) : rgb(116,122,134);
        out property <color> knob: rgb(255,255,255);
        out property <color> knob-shadow: rgba(0,0,0,0.200);
        out property <color> scrollbar: root.dark ? rgba(255,255,255,0.300) : rgba(21,23,28,0.300);
        out property <color> scrollbar-hover: root.dark ? rgba(255,255,255,0.500) : rgba(21,23,28,0.500);
        // The keyboard focus ring.
        out property <color> focus: root.dark ? rgb(255,128,88) : rgb(184,54,10);
        // The welcome sky: dawn in light, dusk in dark, and the words on it.
        out property <color> hero-1: root.dark ? rgb(30,42,72) : rgb(141,179,236);
        out property <color> hero-2: root.dark ? rgb(44,50,80) : rgb(201,211,234);
        out property <color> hero-3: root.dark ? rgb(92,58,66) : rgb(246,201,168);
        out property <color> hero-4: root.dark ? rgb(132,66,46) : rgb(244,162,124);
        out property <color> hero-ink: root.dark ? rgb(243,244,247) : rgb(21,23,28);
        out property <color> hero-ink2: root.dark ? rgba(243,244,247,0.800) : rgba(21,23,28,0.750);
        // On Windows 10 and 11, with a real Semibold and Bold. ("Segoe UI
        // Variable Text" is on 11 only, and drew every weight as regular.)
        out property <string> font: "Segoe UI";
        // Shortcuts, command lines and masked keys. (Cascadia is not on
        // every Windows 10.)
        out property <string> mono: "Consolas";
        // A control that took the focus asks the scroller around it to
        // bring it into view (`Scroller`); window coordinates.
        out property <length> reveal-x;
        out property <length> reveal-y;
        out property <length> reveal-h;
        out property <int> reveal-tick;
        public function reveal(x: length, y: length, h: length) {
            root.reveal-x = x;
            root.reveal-y = y;
            root.reveal-h = h;
            root.reveal-tick += 1;
        }
    }

    // A listed task: its state ("active", "done", "stopped", "queued": what
    // colours it), the chip's word for it (`popover::Shown`), and the second
    // line the brain gave the running one; plan: what a Dry-run would do.
    export struct Row { title: string, state: string, word: string, detail: string, plan: [string] }

    // One turn of a Live conversation: "You" or "SkyNet"; done: final words.
    export struct LiveTurn { who: string, text: string, done: bool }

    // A small drawn sign. Never a font's: the arrow, tick and cross signs are
    // not in Segoe UI, and the renderer drew nothing in their place.
    component Icon inherits Path {
        in property <color> tint: Theme.ink2;
        width: 16px;
        height: 16px;
        viewbox-width: 16;
        viewbox-height: 16;
        stroke: root.tint;
        stroke-width: 1.6px;
    }

    component ChevronIcon inherits Icon { commands: "M 4 6.5 L 8 10.5 L 12 6.5"; }
    component CheckIcon inherits Icon { commands: "M 3 8.5 L 6.5 12 L 13 4.5"; }
    component CrossIcon inherits Icon { commands: "M 4 4 L 12 12 M 12 4 L 4 12"; }
    component DashIcon inherits Icon { commands: "M 3 8 L 13 8"; }
    component GearIcon inherits Icon {
        commands: "M 8 3.7 A 4.3 4.3 0 1 1 7.99 3.7 M 8 6.4 A 1.6 1.6 0 1 1 7.99 6.4 M 8 3.4 L 8 1.4 M 11.25 4.75 L 12.67 3.33 M 12.6 8 L 14.6 8 M 11.25 11.25 L 12.67 12.67 M 8 12.6 L 8 14.6 M 4.75 11.25 L 3.33 12.67 M 3.4 8 L 1.4 8 M 4.75 4.75 L 3.33 3.33";
    }

    // The words of the icon button under the pointer (`TipLayer` draws them);
    // window coordinates.
    global Tip {
        in-out property <string> text;
        in-out property <length> right;
        in-out property <length> bottom;
    }

    // The tooltip, last in a window with icon buttons: over all the rest.
    component TipLayer inherits Rectangle {
        if Tip.text != "": Rectangle {
            width: words.preferred-width + 16px;
            height: 24px;
            x: max(4px, Tip.right - self.width);
            y: Tip.bottom + 6px;
            border-radius: 6px;
            background: Theme.raised;
            border-width: 1px;
            border-color: Theme.hairline-strong;
            words := Text {
                text: Tip.text;
                font-size: 12px;
                color: Theme.ink;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
        }
    }

    // The SkyNet mark (assets/brand, rendered from skynet-mark.svg): the
    // small mark's own pixels up to 32 px, the full mark above.
    component Logo inherits Rectangle {
        width: 22px;
        height: 22px;
        Image {
            width: 100%;
            height: 100%;
            source: root.width <= 32px ? @image-url("../../../assets/brand/skynet-mark-small-48.png") : @image-url("../../../assets/brand/skynet-mark-128.png");
            image-fit: contain;
            image-rendering: smooth;
        }
    }

    // A scrolling column with a thin scrollbar (drag it, or the wheel), that
    // brings a control into view when the keyboard moves the focus to it.
    component Scroller inherits Rectangle {
        in-out property <length> viewport-y <=> fl.viewport-y;
        // How far right of itself the bar sits: in the margin beside it, so
        // that what scrolls is as wide as what is above it.
        in property <length> gutter;
        property <length> room: max(0px, fl.viewport-height - fl.height);
        property <int> tick: Theme.reveal-tick;
        changed tick => {
            if (Theme.reveal-x >= self.absolute-position.x && Theme.reveal-x < self.absolute-position.x + self.width) {
                // Where the control is, from the top of what shows.
                let top = Theme.reveal-y - self.absolute-position.y;
                if (top - fl.viewport-y >= -1px && top - fl.viewport-y < fl.viewport-height) {
                    if (top < 0px) {
                        fl.viewport-y = min(0px, fl.viewport-y - top + 8px);
                    } else if (top + Theme.reveal-h > self.height) {
                        fl.viewport-y = max(-root.room, fl.viewport-y - (top + Theme.reveal-h - self.height) - 8px);
                    }
                }
            }
        }
        fl := Flickable {
            width: root.width;
            height: root.height;
            VerticalLayout {
                @children
            }
        }
        if root.room > 0px: Rectangle {
            x: root.width - 10px + root.gutter;
            width: 10px;
            height: root.height;
            thumb := Rectangle {
                x: (parent.width - self.width) / 2;
                width: drag.has-hover || drag.pressed ? 6px : 4px;
                height: max(28px, root.height * root.height / max(1px, fl.viewport-height));
                y: (-fl.viewport-y / max(1px, root.room)) * (root.height - self.height);
                border-radius: self.width / 2;
                background: drag.has-hover || drag.pressed ? Theme.scrollbar-hover : Theme.scrollbar;
                animate width { duration: 120ms; }
            }
            drag := TouchArea {
                property <length> start;
                pointer-event(e) => {
                    if (e.kind == PointerEventKind.down) {
                        self.start = fl.viewport-y;
                    }
                }
                moved => {
                    if (self.pressed) {
                        fl.viewport-y = max(-root.room, min(0px,
                            self.start - (self.mouse-y - self.pressed-y) * root.room / max(1px, root.height - thumb.height)));
                    }
                }
            }
        }
    }

    component Button inherits Rectangle {
        in property <string> text;
        in property <bool> primary;
        in property <bool> danger;
        in property <bool> accent-text;
        in property <bool> enabled: true;
        // False for buttons outside a scroller (footers): see `Scroller`.
        in property <bool> reveal: true;
        callback clicked;
        height: 32px;
        min-width: label.preferred-width + 28px;
        border-radius: 8px;
        opacity: root.enabled ? 1 : 0.45;
        forward-focus: fs;
        accessible-role: button;
        accessible-label: root.text;
        accessible-enabled: root.enabled;
        accessible-action-default => { if (root.enabled) { root.clicked(); } }
        background: root.primary
            ? (!root.enabled ? Theme.accent : ta.pressed ? Theme.accent-pressed : ta.has-hover ? Theme.accent-hover : Theme.accent)
            : (!root.enabled ? Theme.button : ta.pressed ? Theme.button-pressed : ta.has-hover ? Theme.button-hover : Theme.button);
        border-width: root.primary ? 0 : 1px;
        border-color: Theme.hairline;
        animate background { duration: 120ms; }
        label := Text {
            text: root.text;
            font-family: Theme.font;
            font-size: 13px;
            font-weight: 600;
            color: root.primary ? Theme.on-accent : root.danger ? Theme.cutaway-ink : root.accent-text ? Theme.canopy-ink : Theme.ink;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
        ta := TouchArea {
            enabled: root.enabled;
            mouse-cursor: root.enabled ? pointer : default;
            clicked => { root.clicked(); }
        }
        fs := FocusScope {
            enabled: root.enabled;
            focus-on-click: false;
            focus-gained(r) => {
                if (root.reveal) {
                    Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height);
                }
            }
            key-pressed(e) => {
                if (e.text == Key.Return || e.text == " ") {
                    root.clicked();
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            x: -3px;
            y: -3px;
            width: root.width + 6px;
            height: root.height + 6px;
            border-radius: root.border-radius + 3px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // A round button with one icon in it (the popover's Settings), and its
    // words in a tooltip.
    component IconButton inherits Rectangle {
        out property <color> tint: ta.has-hover ? Theme.ink : Theme.ink2;
        in property <string> label;
        callback clicked;
        width: 30px;
        height: 30px;
        border-radius: 8px;
        forward-focus: fs;
        accessible-role: button;
        accessible-label: root.label;
        accessible-action-default => { root.clicked(); }
        background: ta.pressed ? Theme.pressed : ta.has-hover ? Theme.hover : transparent;
        @children
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => {
                Tip.text = "";
                root.clicked();
            }
            changed has-hover => {
                if (!self.has-hover) {
                    Tip.text = "";
                }
            }
        }
        Timer {
            interval: 500ms;
            running: ta.has-hover && !ta.pressed && Tip.text == "";
            triggered => {
                Tip.right = root.absolute-position.x + root.width;
                Tip.bottom = root.absolute-position.y + root.height;
                Tip.text = root.label;
            }
        }
        fs := FocusScope {
            focus-on-click: false;
            key-pressed(e) => {
                if (e.text == Key.Return || e.text == " ") {
                    root.clicked();
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            x: -3px;
            y: -3px;
            width: root.width + 6px;
            height: root.height + 6px;
            border-radius: 11px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    component Field inherits Rectangle {
        in property <string> placeholder;
        in-out property <string> text;
        in property <bool> secret;
        in property <length> font-size: 13px;
        callback accepted(string);
        // Paste the clipboard here (the key row's Paste button).
        public function paste() {
            input.focus();
            input.select-all();
            input.paste();
        }
        forward-focus: input;
        height: 38px;
        border-radius: 8px;
        background: Theme.sunken;
        border-width: input.has-focus ? 2px : 1px;
        border-color: input.has-focus ? Theme.focus : hover.has-hover ? Theme.control-border-hover : Theme.control-border;
        accessible-role: text-input;
        accessible-label: root.placeholder;
        animate border-color { duration: 150ms; }
        hover := TouchArea {
            mouse-cursor: MouseCursor.text;
            clicked => { input.focus(); }
        }
        placeholder-text := Text {
            x: 12px;
            width: parent.width - 24px;
            height: parent.height;
            text: root.placeholder;
            visible: root.text == "";
            color: Theme.ink3;
            font-family: Theme.font;
            font-size: root.font-size;
            vertical-alignment: center;
            overflow: elide;
        }
        input := TextInput {
            x: 12px;
            width: parent.width - 24px;
            height: parent.height;
            text <=> root.text;
            single-line: true;
            color: Theme.ink;
            font-family: Theme.font;
            font-size: root.font-size;
            vertical-alignment: center;
            input-type: root.secret ? InputType.password : InputType.text;
            selection-background-color: Theme.canopy-soft;
            selection-foreground-color: Theme.ink;
            accepted => { root.accepted(self.text); }
            changed has-focus => {
                if (self.has-focus) {
                    Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height);
                }
            }
        }
    }

    component Segmented inherits Rectangle {
        in property <[string]> items;
        in-out property <int> current;
        in property <string> label;
        // For labels of different lengths: where each item's tab starts, as
        // fractions of the width (items.length + 1 numbers, 0 to 1). Without
        // them, or with the wrong count, the tabs are equal.
        in property <[float]> edges;
        callback changed(int);
        property <length> seg: (self.width - 6px) / max(1, root.items.length);
        property <bool> sized: root.edges.length == root.items.length + 1;
        pure function left(i: int) -> length {
            return 3px + (root.sized ? (root.width - 6px) * root.edges[i] : i * root.seg);
        }
        pure function span(i: int) -> length {
            return root.sized ? (root.width - 6px) * (root.edges[i + 1] - root.edges[i]) : root.seg;
        }
        height: 36px;
        border-radius: 10px;
        background: Theme.sunken;
        border-width: 1px;
        border-color: Theme.hairline;
        forward-focus: fs;
        accessible-role: tab-list;
        accessible-label: root.label;
        accessible-value: root.current >= 0 && root.current < root.items.length ? root.items[root.current] : "";
        function pick(i: int) {
            if (i >= 0 && i < root.items.length && i != root.current) {
                root.current = i;
                root.changed(i);
            }
        }
        Rectangle {
            visible: root.current >= 0;
            x: root.left(root.current);
            y: 3px;
            width: root.span(root.current);
            height: parent.height - 6px;
            border-radius: 8px;
            background: Theme.raised;
            drop-shadow-blur: 6px;
            drop-shadow-offset-y: 1px;
            drop-shadow-color: Theme.shadow;
            animate x { duration: 220ms; easing: ease-out; }
            animate width { duration: 220ms; easing: ease-out; }
        }
        for item[i] in root.items: TouchArea {
            x: root.left(i);
            y: 3px;
            width: root.span(i);
            height: parent.height - 6px;
            mouse-cursor: pointer;
            clicked => { root.pick(i); }
            accessible-role: tab;
            accessible-label: item;
            accessible-item-selectable: true;
            accessible-item-selected: i == root.current;
            accessible-item-index: i;
            accessible-item-count: root.items.length;
            accessible-action-default => { root.pick(i); }
            Rectangle {
                border-radius: 8px;
                background: i == root.current ? transparent : parent.pressed ? Theme.pressed : parent.has-hover ? Theme.hover : transparent;
            }
            Text {
                x: 4px;
                width: parent.width - 8px;
                height: parent.height;
                text: item;
                font-family: Theme.font;
                font-size: 13px;
                font-weight: i == root.current ? 600 : 500;
                color: i == root.current ? Theme.ink : Theme.ink2;
                horizontal-alignment: center;
                vertical-alignment: center;
                overflow: elide;
            }
        }
        fs := FocusScope {
            focus-on-click: false;
            focus-gained(r) => { Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height); }
            key-pressed(e) => {
                if (e.text == Key.RightArrow) {
                    root.pick(min(root.items.length - 1, root.current + 1));
                    return accept;
                }
                if (e.text == Key.LeftArrow) {
                    root.pick(max(0, root.current - 1));
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            x: -3px;
            y: -3px;
            width: root.width + 6px;
            height: root.height + 6px;
            border-radius: 13px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // The list of the picker that is open, one for a window. Not inside the
    // picker: a list whose picker goes away under it (the mode changed from
    // the tray menu, another section of Settings) would end the program.
    global Choices {
        in-out property <[string]> items;
        in-out property <int> current;
        // The highlighted row.
        in-out property <int> lit;
        in-out property <length> x;
        in-out property <length> y;
        in-out property <length> width;
        // The open picker's label, unique in its window.
        in-out property <string> owner;
        in-out property <int> opened;
        // Row `row` was picked: the owner takes it.
        in-out property <int> row;
        in-out property <string> text;
        in-out property <int> picked;
    }

    // Draws `Choices`; last in every window that has a picker.
    component PickerLayer inherits Rectangle {
        property <int> opened: Choices.opened;
        changed opened => { list.show(); }
        function commit(i: int) {
            list.close();
            Choices.row = i;
            Choices.text = Choices.items[i];
            Choices.picked += 1;
        }
        list := PopupWindow {
            x: Choices.x;
            y: Choices.y;
            width: Choices.width;
            height: min(8, Choices.items.length) * 32px + 8px;
            // A click on the scrollbar keeps it open; a row closes it itself.
            close-policy: close-on-click-outside;
            forward-focus: rows-keys;
            Rectangle {
                border-radius: 8px;
                background: Theme.raised;
                border-width: 1px;
                border-color: Theme.hairline-strong;
                drop-shadow-blur: 12px;
                drop-shadow-offset-y: 2px;
                drop-shadow-color: Theme.shadow-strong;
                rows-keys := FocusScope {
                    // Scroll until the highlighted row shows.
                    function follow() {
                        let top = Choices.lit * 32px;
                        if (top + rows.viewport-y < 0px) {
                            rows.viewport-y = -top;
                        } else if (top + 32px + rows.viewport-y > rows.height) {
                            rows.viewport-y = rows.height - 32px - top;
                        }
                    }
                    function light(i: int) {
                        Choices.lit = max(0, min(Choices.items.length - 1, i));
                        self.follow();
                    }
                    init => { self.follow(); }
                    key-pressed(e) => {
                        if (e.text == Key.DownArrow) {
                            self.light(Choices.lit + 1);
                        } else if (e.text == Key.UpArrow) {
                            self.light(Choices.lit - 1);
                        } else if (e.text == Key.Home) {
                            self.light(0);
                        } else if (e.text == Key.End) {
                            self.light(Choices.items.length - 1);
                        } else if (e.text == Key.Return || e.text == " ") {
                            root.commit(Choices.lit);
                        } else if (e.text == Key.Escape || e.text == Key.Tab) {
                            list.close();
                        }
                        // The window behind never gets a key meant for the list.
                        accept
                    }
                    rows := Scroller {
                        x: 4px;
                        y: 4px;
                        width: parent.width - 8px;
                        height: parent.height - 8px;
                        gutter: 3px;
                        VerticalLayout {
                            alignment: start;
                            for item[i] in Choices.items: Rectangle {
                                height: 32px;
                                border-radius: 6px;
                                background: row.pressed ? Theme.pressed : i == Choices.current ? Theme.canopy-soft : row.has-hover || i == Choices.lit ? Theme.hover : transparent;
                                border-width: i == Choices.lit ? 1px : 0px;
                                border-color: Theme.focus;
                                accessible-role: list-item;
                                accessible-label: item;
                                accessible-item-selectable: true;
                                accessible-item-selected: i == Choices.current;
                                accessible-item-index: i;
                                accessible-item-count: Choices.items.length;
                                accessible-action-default => { root.commit(i); }
                                row := TouchArea {
                                    mouse-cursor: pointer;
                                    clicked => { root.commit(i); }
                                }
                                Text {
                                    x: 10px;
                                    width: parent.width - 20px;
                                    height: parent.height;
                                    text: item;
                                    font-family: Theme.font;
                                    font-size: 13px;
                                    font-weight: i == Choices.current ? 600 : 400;
                                    color: Theme.ink;
                                    vertical-alignment: center;
                                    overflow: elide;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // A drop-down list: the chosen item; a click (Space, Enter, Up or Down)
    // opens the others, at most eight rows of them at once (the rest scroll).
    // In the open list Up, Down, Home and End move the highlight, Enter or
    // Space picks it and Esc closes the list: nothing is picked on the way.
    component Picker inherits Rectangle {
        in property <[string]> items;
        in-out property <int> current;
        in property <string> label;
        // The user picked row `i` (a click, or Enter in the open list).
        callback changed(int);
        // A click on the row already chosen counts as a pick too (Background:
        // choosing the same app again binds it again).
        in property <bool> repick;
        function pick(i: int) {
            if (i >= 0 && i < root.items.length && i != root.current) {
                root.current = i;
                root.changed(i);
            }
        }
        function click(i: int) {
            if (root.repick && i >= 0 && i < root.items.length && i == root.current) {
                root.changed(i);
            } else {
                root.pick(i);
            }
        }
        function open-list() {
            if (root.items.length > 0) {
                Choices.items = root.items;
                Choices.current = root.current;
                Choices.lit = max(0, min(root.items.length - 1, root.current));
                Choices.x = root.absolute-position.x;
                Choices.y = root.absolute-position.y + root.height + 4px;
                Choices.width = root.width;
                Choices.owner = root.label;
                Choices.opened += 1;
            }
        }
        property <int> picked: Choices.picked;
        changed picked => {
            // (The words too: the rows may have changed since they were drawn.)
            if (Choices.owner == root.label && Choices.text == root.items[Choices.row]) {
                root.click(Choices.row);
            }
        }
        // The apps were listed again while the list is open: it shows them.
        changed items => {
            if (Choices.owner == root.label) {
                Choices.items = root.items;
                Choices.current = root.current;
            }
        }
        height: 38px;
        border-radius: 8px;
        background: open.pressed ? Theme.pressed : open.has-hover ? Theme.hover : Theme.sunken;
        border-width: 1px;
        border-color: open.has-hover ? Theme.control-border-hover : Theme.control-border;
        forward-focus: fs;
        accessible-role: combobox;
        accessible-label: root.label;
        accessible-expandable: true;
        accessible-action-expand => { root.open-list(); }
        accessible-action-default => { root.open-list(); }
        accessible-value: root.current >= 0 && root.current < root.items.length ? root.items[root.current] : "";
        Text {
            x: 12px;
            width: parent.width - 44px;
            height: parent.height;
            text: root.current >= 0 && root.current < root.items.length ? root.items[root.current] : "";
            font-family: Theme.font;
            font-size: 13px;
            color: Theme.ink;
            vertical-alignment: center;
            overflow: elide;
        }
        ChevronIcon { x: parent.width - 28px; }
        open := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.open-list(); }
        }
        fs := FocusScope {
            focus-on-click: false;
            focus-gained(r) => { Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height); }
            key-pressed(e) => {
                if (e.text == Key.DownArrow || e.text == Key.UpArrow || e.text == Key.Return || e.text == " ") {
                    root.open-list();
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            x: -3px;
            y: -3px;
            width: root.width + 6px;
            height: root.height + 6px;
            border-radius: 11px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // A switch with its words; a click anywhere on the row flips it.
    component Toggle inherits Rectangle {
        in property <string> text;
        in-out property <bool> on;
        // Only a click (or Space): setting `on` from code is not a flip.
        callback toggled(bool);
        min-height: 30px;
        forward-focus: fs;
        accessible-role: switch;
        accessible-label: root.text;
        accessible-checkable: true;
        accessible-checked: root.on;
        accessible-action-default => { root.flip(); }
        function flip() {
            root.on = !root.on;
            root.toggled(root.on);
        }
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.flip(); }
        }
        HorizontalLayout {
            spacing: 12px;
            alignment: space-between;
            Text {
                text: root.text;
                font-family: Theme.font;
                font-size: 13px;
                color: Theme.ink;
                wrap: word-wrap;
                vertical-alignment: center;
                horizontal-stretch: 1;
            }
            VerticalLayout {
                alignment: center;
                Rectangle {
                    width: 40px;
                    height: 22px;
                    border-radius: 11px;
                    background: root.on ? (ta.pressed ? Theme.accent-pressed : Theme.canopy) : (ta.has-hover ? Theme.switch-off-hover : Theme.switch-off);
                    animate background { duration: 150ms; }
                    Rectangle {
                        x: root.on ? 21px : 3px;
                        y: 3px;
                        width: 16px;
                        height: 16px;
                        border-radius: 8px;
                        background: Theme.knob;
                        drop-shadow-blur: 2px;
                        drop-shadow-color: Theme.knob-shadow;
                        animate x { duration: 160ms; easing: ease-out; }
                    }
                    if fs.has-focus: Rectangle {
                        x: -3px;
                        y: -3px;
                        width: parent.width + 6px;
                        height: parent.height + 6px;
                        border-radius: 14px;
                        border-width: 2px;
                        border-color: Theme.focus;
                    }
                }
            }
        }
        fs := FocusScope {
            focus-on-click: false;
            focus-gained(r) => { Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height); }
            key-pressed(e) => {
                if (e.text == " " || e.text == Key.Return) {
                    root.flip();
                    return accept;
                }
                reject
            }
        }
    }

    component Card inherits Rectangle {
        border-radius: 10px;
        background: Theme.card;
        border-width: 1px;
        border-color: Theme.hairline;
    }

    component SectionTitle inherits Text {
        font-family: Theme.font;
        font-size: 11px;
        font-weight: 600;
        color: Theme.ink3;
        letter-spacing: 0.4px;
        wrap: word-wrap;
    }

    // A small secondary line under a control.
    component Hint inherits Text {
        font-family: Theme.font;
        font-size: 12px;
        color: Theme.ink2;
        wrap: word-wrap;
    }

    // One choice of a list: a radio dot and its text.
    component Choice inherits Rectangle {
        in property <string> text;
        in property <bool> selected;
        callback clicked;
        min-height: 32px;
        border-radius: 6px;
        forward-focus: fs;
        accessible-role: radio-button;
        accessible-label: root.text;
        accessible-checkable: true;
        accessible-checked: root.selected;
        accessible-action-default => { root.clicked(); }
        background: ta.pressed ? Theme.pressed : ta.has-hover ? Theme.hover : transparent;
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
        HorizontalLayout {
            padding-left: 6px;
            padding-right: 6px;
            spacing: 10px;
            VerticalLayout {
                alignment: center;
                Rectangle {
                    width: 16px;
                    height: 16px;
                    border-radius: 8px;
                    border-width: root.selected ? 5px : 1.5px;
                    border-color: root.selected ? Theme.canopy : Theme.switch-off;
                    background: Theme.surface;
                }
            }
            Text {
                text: root.text;
                font-family: Theme.font;
                font-size: 13px;
                color: Theme.ink;
                vertical-alignment: center;
                wrap: word-wrap;
                horizontal-stretch: 1;
            }
        }
        fs := FocusScope {
            focus-on-click: false;
            focus-gained(r) => { Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height); }
            key-pressed(e) => {
                if (e.text == " " || e.text == Key.Return) {
                    root.clicked();
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            border-radius: 6px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // A task: its title, a state chip, and Stop while it runs.
    component TaskCard inherits Card {
        in property <string> title;
        in property <string> state;
        // The chip's word: "Done", or "Planned" for a Dry-run task that finished.
        in property <string> word;
        // What the running task is doing right now, in the brain's words.
        in property <string> detail;
        callback stop();
        property <color> tint: root.state == "active" ? Theme.canopy
            : root.state == "done" ? Theme.landed
            : root.state == "stopped" ? Theme.ink3
            : Theme.sky;
        property <color> tint-ink: root.state == "active" ? Theme.canopy-ink
            : root.state == "done" ? Theme.landed-ink
            : root.state == "stopped" ? Theme.ink3
            : Theme.sky-ink;
        min-height: 52px;
        HorizontalLayout {
            padding: 12px;
            spacing: 10px;
            VerticalLayout {
                alignment: center;
                Rectangle {
                    width: 10px;
                    height: 10px;
                    border-radius: 5px;
                    background: root.tint;
                }
            }
            if root.detail == "": Text {
                text: root.title;
                font-family: Theme.font;
                font-size: 13px;
                font-weight: root.state == "active" ? 600 : 500;
                color: root.state == "stopped" ? Theme.ink2 : Theme.ink;
                overflow: elide;
                vertical-alignment: center;
                horizontal-stretch: 1;
            }
            // With a second line from the brain ("Typing in Search"): the
            // title and it, as the brain sent it, one above the other.
            if root.detail != "": VerticalLayout {
                alignment: center;
                horizontal-stretch: 1;
                min-width: 0px;
                Text {
                    text: root.title;
                    font-family: Theme.font;
                    font-size: 13px;
                    font-weight: root.state == "active" ? 600 : 500;
                    color: root.state == "stopped" ? Theme.ink2 : Theme.ink;
                    overflow: elide;
                }
                Text {
                    text: root.detail;
                    font-family: Theme.font;
                    font-size: 11px;
                    color: Theme.ink3;
                    overflow: elide;
                }
            }
            VerticalLayout {
                alignment: center;
                Rectangle {
                    height: 22px;
                    width: chip.preferred-width + 16px;
                    border-radius: 11px;
                    background: root.tint.with-alpha(0.12);
                    chip := Text {
                        text: root.word;
                        font-family: Theme.font;
                        font-size: 11px;
                        font-weight: 600;
                        color: root.tint-ink;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                }
            }
            if root.state == "active": VerticalLayout {
                alignment: center;
                Button {
                    text: "Stop";
                    danger: true;
                    height: 28px;
                    clicked => { root.stop(); }
                }
            }
        }
    }

    export component Popover inherits Window {
        title: "SkyNet";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        // A panel by the tray, never a document window: 400px wide and at most
        // 900px high, with no maximize box (system::no_maximize). The window
        // itself is never given a fixed size, so whatever size Windows makes it
        // all of it is painted; the content stays 400px wide at its top left.
        min-width: 400px;
        preferred-width: 400px;
        max-width: 400px;
        max-height: 900px;
        preferred-height: 560px;
        min-height: 420px;
        no-frame: true;
        always-on-top: true;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: ask-field;
        in property <string> status: "Starting";
        in property <string> message;
        // Buttons under the message for what it asks (open Settings > Voice,
        // Use or Cancel), shown only with the message they came with.
        in property <string> offer-for;
        in property <string> offer;
        in property <string> offer-alt;
        callback offer-taken(bool);
        property <bool> offering: root.offer != "" && root.offer-for == root.message && root.message != "";
        in property <[Row]> tasks;
        in-out property <int> mode-index: 0;
        in-out property <string> app-name;
        in-out property <bool> picking-app;
        // The Background picker: what each row says, and the executable stem
        // behind it (what is stored and bound), the chosen row.
        in property <[string]> target-apps;
        in property <[string]> target-keys;
        in-out property <int> target-index;
        // The chosen app as the picker names it ("Task Manager"), else the stored one.
        property <string> chosen-app: root.target-index > 0 && root.target-index < root.target-apps.length
            ? root.target-apps[root.target-index] : root.app-name;
        callback refresh-targets();
        in-out property <bool> live;
        in property <bool> talking;
        // Live: Starting, Listening and watching, or empty.
        in property <string> live-detail;
        // The last few turns of the Live conversation.
        in property <[LiveTurn]> transcript;
        callback live-toggled(bool);
        // True when the request was sent: only then the field is emptied.
        callback ask(string) -> bool;
        // A request that was sent after all did not go out: back in the
        // field, unless something else is typed there by now.
        public function give-back(text: string) {
            if (ask-field.text == "") {
                ask-field.text = text;
            }
        }
        callback stop();
        callback mode-changed(int);
        callback app-changed(string);
        // The show/hide shortcut, once it works ("" while it does not).
        in property <string> hide-shortcut;
        // Speech to text is on: Ctrl+Space listens (`voice::talk_blocked`).
        in property <bool> voice-on: true;
        callback open-settings();
        callback open-history();
        callback hide-me();
        property <color> status-tint: root.status == "Offline" ? Theme.cutaway
            : root.status == "Waiting for you" ? Theme.hold
            : (root.status == "Thinking" || root.status == "Working" || root.status == "Acting") ? Theme.canopy
            : (root.status == "Paused" || root.status == "Stopped" || root.status == "Starting") ? Theme.ink3
            : Theme.landed;
        // The window's height, for the rule below. A rule that shapes the
        // layout cannot read `root.height` (the window's size follows the
        // layout's limits, so that is a binding loop): this copy is set when
        // the size changes. The window opens 560px high, less on a short
        // screen, 420px at the least.
        property <length> room: 560px;
        changed height => {
            root.room = root.height;
            root.resized();
        }
        changed width => { root.resized(); }
        // Its size changed: a panel made full screen (Win+Up, Snap, a double
        // click) is put back, and the whole window is drawn again.
        callback resized();
        // How tall the content is at its least, rows 12px apart with their
        // hints: the paddings, each row that shows with the gap above it (the
        // first has none), the transcript, banner and task list at the least
        // they keep, and 24px for what is not measured to the pixel. Rows
        // measured on the shots; constants and what shows only, never the
        // layout's own sizes (they depend on this: a loop).
        property <length> need: 16px + 60px - 12px + 24px
            + 30px + 12px
            + 46px + 12px
            + (root.talking ? 40px + 12px : 0px)
            + 36px + 12px
            + (root.mode-index == 1 ? 38px + 12px + 16px + 12px : 0px)
            + 30px + 12px
            + (root.live && root.live-detail != "" ? 16px + 12px : 0px)
            + (root.transcript.length > 0 ? 48px + 12px : 0px)
            + (root.mode-index != 1 ? 16px + 12px : 0px)
            + (root.message != "" ? (root.offering ? 116px : 44px) + 12px : 0px)
            + (root.offering ? 32px + 12px : 0px)
            + 1px + 12px + 13px + 12px
            + (root.tasks.length > 0 ? 52px + 12px : 32px + 12px + 12px);
        // Too short for all of that. The window then gives up what can be
        // done without (hints, the rule, the section title, the push-to-talk
        // banner, the gaps) and the transcript and banner scroll in less, so
        // that the task list keeps a row and the buttons below stay.
        property <bool> tight: root.need > root.room;
        Rectangle {
            border-width: 1px;
            border-color: Theme.hairline-strong;
        }
        FocusScope {
            x: 0;
            y: 0;
            width: min(root.width, 400px);
            height: root.height;
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.hide-me();
                    return accept;
                }
                reject
            }
            VerticalLayout {
                padding: 16px;
                padding-top: root.tight ? 10px : 16px;
                // The footer (below) is not part of this flow: its row, the
                // 12px gap above it and the margin under it. (Its box starts
                // 62px up, so a short window keeps the last row clear of it.)
                padding-bottom: root.tight ? 62px : 60px;
                spacing: root.tight ? 6px : 12px;
                // Header: the mark, the name, the state, Settings.
                HorizontalLayout {
                    spacing: 10px;
                    VerticalLayout { alignment: center; Logo { } }
                    Text {
                        text: "SkyNet";
                        font-size: 17px;
                        font-weight: 700;
                        color: Theme.ink;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1; }
                    // The state's own backing: when its words change length the
                    // dot moves, and what the dot was drawn over is painted again.
                    Rectangle {
                        background: Theme.surface;
                        HorizontalLayout {
                            spacing: 6px;
                            VerticalLayout {
                                alignment: center;
                                Rectangle {
                                    width: 8px;
                                    height: 8px;
                                    border-radius: 4px;
                                    background: root.talking ? Theme.canopy : root.status-tint;
                                    animate background { duration: 200ms; }
                                }
                            }
                            Text {
                                // "Listening" only while a microphone is open: push to
                                // talk held, or Live on. Otherwise an idle SkyNet is Ready.
                                text: root.talking || (root.live && root.status == "Ready") ? "Listening" : root.status;
                                font-size: 12px;
                                font-weight: 600;
                                color: Theme.ink2;
                                vertical-alignment: center;
                                // A long app name ("Open Microsoft Visual Studio
                                // Code Insiders") is cut short: the state never
                                // pushes the buttons out of the window.
                                max-width: 170px;
                                overflow: elide;
                            }
                        }
                    }
                    VerticalLayout {
                        alignment: center;
                        hide-button := IconButton {
                            label: root.hide-shortcut == "" ? "Hide SkyNet" : "Hide SkyNet (" + root.hide-shortcut + ")";
                            clicked => { root.hide-me(); }
                            DashIcon { tint: hide-button.tint; }
                        }
                    }
                    VerticalLayout {
                        alignment: center;
                        settings-button := IconButton {
                            label: "Settings";
                            clicked => { root.open-settings(); }
                            GearIcon { tint: settings-button.tint; }
                        }
                    }
                }
                ask-field := Field {
                    height: 46px;
                    font-size: 14px;
                    placeholder: root.talking ? "Listening… let go of Ctrl+Space to send"
                        : root.live ? "Live: just talk, SkyNet listens"
                        : root.voice-on ? "Ask SkyNet, or hold Ctrl+Space to talk" : "Ask SkyNet";
                    accepted(text) => {
                        if (root.ask(text)) {
                            self.text = "";
                        }
                    }
                }
                // (The ask field says it too, so a short window leaves it out.)
                if root.talking && !root.tight: Rectangle {
                    height: 40px;
                    border-radius: 8px;
                    background: Theme.canopy-soft;
                    border-width: 1px;
                    border-color: Theme.canopy;
                    HorizontalLayout {
                        padding-left: 12px;
                        padding-right: 12px;
                        spacing: 10px;
                        VerticalLayout {
                            alignment: center;
                            Rectangle {
                                width: 10px;
                                height: 10px;
                                border-radius: 5px;
                                background: Theme.canopy;
                            }
                        }
                        Text {
                            text: "Listening… let go of Ctrl+Space to send";
                            font-size: 13px;
                            font-weight: 600;
                            color: Theme.ink;
                            vertical-alignment: center;
                            horizontal-stretch: 1;
                            overflow: elide;
                        }
                    }
                }
                Segmented {
                    label: "Mode";
                    items: ["Dry-run", "Background", "Guide", "Drive"];
                    current <=> root.mode-index;
                    changed(i) => { root.mode-changed(i); }
                }
                if root.mode-index == 1: HorizontalLayout {
                    spacing: 8px;
                    Picker {
                        horizontal-stretch: 1;
                        label: "Background app";
                        repick: true;
                        items: root.target-apps;
                        current <=> root.target-index;
                        changed(i) => { root.app-changed(i > 0 ? root.target-keys[i] : ""); }
                    }
                    Button { text: "Refresh"; clicked => { root.refresh-targets(); } }
                }
                // (Where to choose the app stays said, in a short window too.)
                if root.mode-index == 1 && (!root.tight || root.picking-app): Hint {
                    text: root.picking-app ? "Choose an open app for Background commands and Live."
                        : "Background targets " + root.chosen-app + ". Your pointer stays put.";
                }
                Toggle {
                    text: "Live: talk and SkyNet acts while you speak";
                    on <=> root.live;
                    toggled(v) => { root.live-toggled(v); }
                }
                if root.live && root.live-detail != "" && !root.tight: Hint {
                    text: root.live-detail;
                }
                if root.transcript.length > 0: Card {
                    // As tall as the turns, up to 150px. In a short window up to
                    // 100px, and down to its newest line, with the banner below
                    // giving up height as much as this does.
                    vertical-stretch: 0;
                    min-height: root.tight ? 28px : 48px;
                    preferred-height: min(turns.preferred-height, root.tight ? 100px : 150px);
                    lines := Flickable {
                        height: parent.height;
                        viewport-height: turns.preferred-height;
                        // The newest turn in view.
                        viewport-y: min(0px, self.height - turns.preferred-height);
                        turns := VerticalLayout {
                            padding: root.tight ? 6px : 10px;
                            spacing: 4px;
                            for t in root.transcript: HorizontalLayout {
                                spacing: 8px;
                                Text {
                                    text: t.who;
                                    width: 44px;
                                    font-size: 12px;
                                    font-weight: 600;
                                    color: t.who == "You" ? Theme.ink2 : Theme.canopy-ink;
                                }
                                Text {
                                    text: t.text;
                                    font-size: 12px;
                                    color: t.done ? Theme.ink : Theme.ink2;
                                    wrap: word-wrap;
                                    horizontal-stretch: 1;
                                }
                            }
                        }
                    }
                }
                // (Drive's warning stays in a short window: the others go.)
                if root.mode-index != 1 && (!root.tight || root.mode-index == 3): Hint {
                    text: root.mode-index == 0 ? "Plans and shows each step. Nothing is clicked or typed."
                        : root.mode-index == 2 ? "Points and explains. You do the clicking."
                        : "Uses your real mouse and keyboard. Move the mouse to take over.";
                }
                // A long message scrolls inside its banner, and a short window
                // takes height from the banner (and the transcript): the task
                // list keeps a row and the footer stays in view.
                if root.message != "": Rectangle {
                    // Its own height, no more (the task list takes what is left):
                    // up to 116px, 72px in a short window, and two lines at
                    // the least (the transcript gives way before it does). A
                    // question with buttons under it is shown whole, in a short
                    // window too: Use or Cancel answers all of it.
                    vertical-stretch: 0;
                    min-height: root.offering ? note.preferred-height + (root.tight ? 12px : 20px) : 44px;
                    preferred-height: root.offering ? note.preferred-height + (root.tight ? 12px : 20px)
                        : min(note.preferred-height + (root.tight ? 12px : 20px), root.tight ? 72px : 116px);
                    border-radius: 8px;
                    background: Theme.hold.with-alpha(0.12);
                    border-width: 1px;
                    border-color: Theme.hold.with-alpha(0.35);
                    Scroller {
                        VerticalLayout {
                            padding: root.tight ? 6px : 10px;
                            note := Text {
                                text: root.message;
                                font-size: 12px;
                                color: Theme.ink;
                                wrap: word-wrap;
                                vertical-alignment: center;
                            }
                        }
                    }
                }
                if root.offering: HorizontalLayout {
                    alignment: end;
                    spacing: 8px;
                    if root.offer-alt != "": Button { text: root.offer-alt; clicked => { root.offer-taken(false); } }
                    Button { text: root.offer; primary: true; clicked => { root.offer-taken(true); } }
                }
                if !root.tight: Rectangle { height: 1px; background: Theme.hairline; }
                if !root.tight || root.tasks.length == 0: SectionTitle { text: root.tasks.length == 0 ? "NOTHING YET" : "TASKS"; }
                if root.tasks.length == 0 && !root.tight: Text {
                    // The second sentence follows the mode.
                    text: "Type a request above and press Enter. " + (
                        root.mode-index == 0 ? "Dry-run is on, so nothing is clicked."
                        : root.mode-index == 1 && root.picking-app ? "Open the app first, then click Refresh."
                        : root.mode-index == 1 ? "Background is on: SkyNet works only in the app you picked."
                        : root.mode-index == 2 ? "Guide is on: SkyNet points, and you do the clicking."
                        : "Drive is on: SkyNet uses your mouse and keyboard. Move the mouse to take over.");
                    font-size: 12px;
                    color: Theme.ink3;
                    wrap: word-wrap;
                }
                Scroller {
                    gutter: 12px;
                    // The list gives way first when the window is short, but
                    // never below one row (the transcript and the banner give
                    // way after it, down to theirs).
                    vertical-stretch: 1;
                    min-height: root.tasks.length > 0 ? 52px : 0px;
                    VerticalLayout {
                        alignment: start;
                        spacing: 8px;
                        for t in root.tasks: VerticalLayout {
                            spacing: 6px;
                            TaskCard {
                                title: t.title;
                                state: t.state;
                                word: t.word;
                                detail: t.detail;
                                stop => { root.stop(); }
                            }
                            // Dry-run: what it would do, under the task.
                            if t.plan.length > 0: VerticalLayout {
                                padding-left: 32px;
                                padding-right: 12px;
                                padding-bottom: 4px;
                                spacing: 3px;
                                for line in t.plan: Text {
                                    text: line;
                                    font-family: Theme.font;
                                    font-size: 12px;
                                    color: Theme.ink2;
                                    wrap: word-wrap;
                                }
                            }
                        }
                    }
                }
            }
            // The footer sits under the content, not in its flow: a window too
            // short for everything above cuts that off, never these buttons.
            Rectangle {
                // Inside the window's 1px frame; the row itself is 32px high,
                // 16px from the sides and the bottom.
                x: 1px;
                y: parent.height - self.height - 1px;
                width: parent.width - 2px;
                height: 61px;
                background: Theme.surface;
                // Nothing cut off behind it can be clicked through it.
                TouchArea { }
                HorizontalLayout {
                    padding-left: 15px;
                    padding-right: 15px;
                    padding-top: 14px;
                    padding-bottom: 15px;
                    spacing: 6px;
                    if root.voice-on: Text {
                        text: "Hold";
                        font-size: 11px;
                        color: Theme.ink3;
                        vertical-alignment: center;
                    }
                    if root.voice-on: VerticalLayout {
                        alignment: center;
                        Rectangle {
                            height: 18px;
                            width: keys.preferred-width + 10px;
                            border-radius: 4px;
                            background: Theme.sunken;
                            border-width: 1px;
                            border-color: Theme.hairline-strong;
                            keys := Text {
                                text: "Ctrl+Space";
                                font-family: Theme.mono;
                                font-size: 10px;
                                color: Theme.ink2;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                        }
                    }
                    Text {
                        text: root.voice-on ? "to talk · Esc twice stops all" : "Esc twice stops all";
                        font-size: 11px;
                        color: Theme.ink3;
                        vertical-alignment: center;
                        horizontal-stretch: 1;
                        overflow: elide;
                    }
                    Button { text: "History"; reveal: false; clicked => { root.open-history(); } }
                    Button {
                        text: "Stop";
                        danger: true;
                        reveal: false;
                        clicked => { root.stop(); }
                    }
                }
            }
        }
        PickerLayer { }
        TipLayer { }
    }

    // The countdown ring: an arc for the time left.
    component Ring inherits Rectangle {
        in property <float> fraction;
        in property <string> label;
        width: 28px;
        height: 28px;
        property <float> f: max(0.001, min(0.999, root.fraction));
        property <angle> sweep: root.f * 360deg;
        Path {
            width: 100%;
            height: 100%;
            viewbox-width: 28;
            viewbox-height: 28;
            stroke: Theme.hairline-strong;
            stroke-width: 2.4px;
            commands: "M 14 2.5 A 11.5 11.5 0 1 1 13.99 2.5";
        }
        Path {
            width: 100%;
            height: 100%;
            viewbox-width: 28;
            viewbox-height: 28;
            stroke: Theme.hold;
            stroke-width: 2.4px;
            commands: "M 14 2.5 A 11.5 11.5 0 " + (root.f > 0.5 ? "1" : "0") + " 1 "
                + (14 + 11.5 * sin(root.sweep)) + " " + (14 - 11.5 * cos(root.sweep));
        }
        Text {
            text: root.label;
            font-family: Theme.mono;
            font-size: 11px;
            font-weight: 700;
            color: Theme.ink;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
    }

    export component ConfirmPill inherits Window {
        title: "SkyNet asks";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        preferred-width: 460px;
        preferred-height: root.wanted-height;
        // One line, or as tall as the whole question needs: what is being
        // confirmed is not cut off (only one far longer than any real one).
        out property <length> wanted-height: max(56px, min(question.preferred-height, 210px) + limit.preferred-height + 20px);
        no-frame: true;
        always-on-top: true;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: keys;
        in property <string> summary;
        in property <int> seconds;
        in property <float> fraction: 1;
        callback cancel();
        callback allow();
        Rectangle {
            border-width: 1px;
            border-color: Theme.hairline-strong;
            border-radius: 0;
        }
        // Esc is a no. Enter is not a yes: a stray key must never confirm.
        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.cancel();
                    return accept;
                }
                reject
            }
            HorizontalLayout {
                padding-left: 14px;
                padding-right: 10px;
                spacing: 10px;
                VerticalLayout {
                    alignment: center;
                    Ring {
                        fraction: root.fraction;
                        label: root.seconds;
                    }
                }
                VerticalLayout {
                    alignment: center;
                    horizontal-stretch: 1;
                    question := Text {
                        text: root.summary;
                        // Its own width, not the window's: the height the pill
                        // asks for is right before the window has it.
                        width: 230px;
                        max-height: 210px;
                        font-size: 13px;
                        font-weight: 600;
                        color: Theme.ink;
                        wrap: word-wrap;
                        overflow: elide;
                    }
                    // Doing nothing is a no.
                    limit := Text {
                        text: "Cancels in " + root.seconds + " s";
                        font-size: 12px;
                        color: Theme.ink2;
                    }
                }
                VerticalLayout {
                    alignment: center;
                    Rectangle { width: 1px; height: 20px; background: Theme.hairline-strong; }
                }
                VerticalLayout {
                    alignment: center;
                    Button { text: "Cancel"; clicked => { root.cancel(); } }
                }
                VerticalLayout {
                    alignment: center;
                    Button { text: "Allow"; accent-text: true; clicked => { root.allow(); } }
                }
            }
        }
    }

    export component Disclosure inherits Window {
        title: "Welcome to SkyNet";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        // A dialog: fixed width, as tall as its content, no maximize box.
        width: 560px;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: keys;
        in property <string> heading;
        in property <[string]> points;
        callback accept();
        callback quit();
        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Return) {
                    root.accept();
                    return EventResult.accept;
                }
                reject
            }
            VerticalLayout {
                Rectangle {
                    height: 120px;
                    background: @linear-gradient(180deg, Theme.hero-1 0%, Theme.hero-2 40%, Theme.hero-3 75%, Theme.hero-4 100%);
                    VerticalLayout {
                        padding: 24px;
                        spacing: 8px;
                        alignment: end;
                        HorizontalLayout {
                            spacing: 10px;
                            Logo { width: 28px; height: 28px; }
                            Text {
                                text: "SkyNet";
                                font-size: 22px;
                                font-weight: 700;
                                color: Theme.hero-ink;
                                vertical-alignment: center;
                            }
                        }
                        Text {
                            text: "You talk. It clicks.";
                            font-size: 13px;
                            color: Theme.hero-ink2;
                        }
                    }
                }
                VerticalLayout {
                    padding: 24px;
                    spacing: 14px;
                    Text {
                        text: root.heading;
                        font-size: 18px;
                        font-weight: 700;
                        color: Theme.ink;
                        wrap: word-wrap;
                    }
                    for p[i] in root.points: HorizontalLayout {
                        spacing: 12px;
                        VerticalLayout {
                            alignment: start;
                            Rectangle {
                                width: 22px;
                                height: 22px;
                                border-radius: 11px;
                                background: Theme.canopy-soft;
                                Text {
                                    text: i + 1;
                                    font-size: 11px;
                                    font-weight: 700;
                                    color: Theme.canopy-ink;
                                    horizontal-alignment: center;
                                    vertical-alignment: center;
                                }
                            }
                        }
                        Text {
                            text: p;
                            font-size: 13px;
                            color: Theme.ink;
                            wrap: word-wrap;
                            horizontal-stretch: 1;
                        }
                    }
                    HorizontalLayout {
                        spacing: 10px;
                        alignment: end;
                        padding-top: 8px;
                        Button { text: "Quit"; clicked => { root.quit(); } }
                        Button { text: "I understand, continue"; primary: true; clicked => { root.accept(); } }
                    }
                }
            }
        }
    }

    // One section in Settings' sidebar.
    component NavItem inherits Rectangle {
        in property <string> text;
        in property <bool> selected;
        callback clicked;
        height: 34px;
        border-radius: 6px;
        forward-focus: fs;
        accessible-role: tab;
        accessible-label: root.text;
        accessible-action-default => { root.clicked(); }
        background: root.selected ? Theme.canopy-soft : ta.pressed ? Theme.pressed : ta.has-hover ? Theme.hover : transparent;
        Rectangle {
            x: 0;
            y: (parent.height - 16px) / 2;
            width: 3px;
            height: 16px;
            border-radius: 1.5px;
            background: Theme.canopy;
            visible: root.selected;
        }
        Text {
            x: 12px;
            width: parent.width - 20px;
            height: parent.height;
            text: root.text;
            font-size: 13px;
            font-weight: root.selected ? 600 : 500;
            color: root.selected ? Theme.ink : Theme.ink2;
            vertical-alignment: center;
            overflow: elide;
        }
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
        fs := FocusScope {
            focus-on-click: false;
            key-pressed(e) => {
                if (e.text == Key.Return || e.text == " ") {
                    root.clicked();
                    return accept;
                }
                reject
            }
        }
        if fs.has-focus: Rectangle {
            border-radius: 6px;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // A label over its field, in a Settings card.
    component Label inherits Text {
        font-size: 12px;
        font-weight: 600;
        color: Theme.ink2;
    }

    // A provider's key where the provider is chosen (`providers::Row`).
    export struct KeyRowData {
        shown: bool,
        label: string,
        env: string,
        saved: bool,
        preview: string,
        tested: bool,
        status: string,
        can-test: bool,
        hint: string,
    }

    // A provider's key, right under its picker. No key yet: a masked field
    // (Show to check it) and Paste, then Save key and Test key. Saved: the
    // field goes away; the provider, a masked preview (prefix, dots, last
    // four), Saved or Tested, Replace, and Remove (asked once more, inline).
    component KeyRow inherits Rectangle {
        in property <KeyRowData> data;
        // The pasted key until it is saved (Save settings and setup's
        // Continue save it too).
        in-out property <string> value;
        // Goes up when the window saved the pasted keys itself.
        in property <int> saves;
        in property <bool> hint-visible: true;
        callback test(string, string);
        // True when it was saved: the field empties.
        callback save(string, string) -> bool;
        callback remove(string);
        // Replace or Cancel: what was said about the other key goes.
        callback forget(string);
        property <bool> show-key;
        property <bool> replacing;
        property <bool> confirm-remove;
        property <bool> entering: !root.data.saved || root.replacing;
        function start-over() {
            root.value = "";
            root.replacing = false;
            root.confirm-remove = false;
            root.show-key = false;
        }
        // Another provider's row now: nothing typed or asked about the one
        // before may reach it.
        property <string> env: root.data.env;
        changed env => { root.start-over(); }
        // Back in this section with a key pasted over a saved one: shown, not
        // only saved with the rest.
        init => { root.replacing = root.data.saved && root.value != ""; }
        changed saves => { root.start-over(); }
        function save-now() {
            if (root.value != "" && root.save(root.data.env, root.value)) {
                root.start-over();
            }
        }
        VerticalLayout {
            spacing: 6px;
            if !root.entering: HorizontalLayout {
                spacing: 8px;
                VerticalLayout {
                    alignment: center;
                    horizontal-stretch: 1;
                    spacing: 2px;
                    HorizontalLayout {
                        spacing: 5px;
                        Text { text: root.data.label + " key"; font-size: 13px; font-weight: 600; color: Theme.ink; vertical-alignment: center; overflow: elide; }
                        VerticalLayout { alignment: center; padding-left: 3px; CheckIcon { width: 12px; height: 12px; tint: Theme.landed-ink; } }
                        Text {
                            horizontal-stretch: 1;
                            text: root.data.tested ? "Tested" : "Saved";
                            font-size: 12px;
                            font-weight: 600;
                            color: Theme.landed-ink;
                            vertical-alignment: center;
                        }
                    }
                    Text {
                        text: root.data.preview;
                        font-family: Theme.mono;
                        font-size: 12px;
                        color: Theme.ink2;
                        accessible-role: text;
                        accessible-label: "Saved " + root.data.label + " key, shown masked";
                    }
                }
                if !root.confirm-remove: HorizontalLayout {
                    spacing: 6px;
                    alignment: end;
                    if root.data.can-test: VerticalLayout { alignment: center; Button { text: "Test key"; clicked => { root.test(root.data.env, ""); } } }
                    VerticalLayout {
                        alignment: center;
                        Button {
                            text: "Replace";
                            accent-text: true;
                            clicked => {
                                root.start-over();
                                root.replacing = true;
                                root.forget(root.data.env);
                            }
                        }
                    }
                    VerticalLayout { alignment: center; Button { text: "Remove"; danger: true; clicked => { root.confirm-remove = true; } } }
                }
                if root.confirm-remove: HorizontalLayout {
                    spacing: 6px;
                    alignment: end;
                    Text { text: "Remove key?"; font-size: 13px; font-weight: 600; color: Theme.ink; vertical-alignment: center; }
                    VerticalLayout {
                        alignment: center;
                        Button {
                            text: "Yes";
                            danger: true;
                            clicked => {
                                root.start-over();
                                root.remove(root.data.env);
                            }
                        }
                    }
                    VerticalLayout { alignment: center; Button { text: "Cancel"; clicked => { root.confirm-remove = false; } } }
                }
            }
            if root.entering: HorizontalLayout {
                spacing: 6px;
                field := Field {
                    horizontal-stretch: 1;
                    min-width: 140px;
                    secret: !root.show-key;
                    text <=> root.value;
                    placeholder: "Paste the " + root.data.label + " key";
                    accepted => { root.save-now(); }
                }
                Button { text: root.show-key ? "Hide" : "Show"; height: 38px; clicked => { root.show-key = !root.show-key; } }
                Button { text: "Paste"; height: 38px; clicked => { field.paste(); } }
            }
            // A row of their own: all of them fit in the narrowest window.
            if root.entering: HorizontalLayout {
                spacing: 6px;
                alignment: start;
                Button { text: "Save key"; primary: true; enabled: root.value != ""; clicked => { root.save-now(); } }
                if root.data.can-test: Button {
                    text: "Test key";
                    enabled: root.value != "";
                    clicked => { root.test(root.data.env, root.value); }
                }
                if root.replacing: Button {
                    text: "Cancel";
                    clicked => {
                        root.start-over();
                        root.forget(root.data.env);
                    }
                }
            }
            if root.data.status != "": Hint { text: root.data.status; color: root.data.tested ? Theme.landed-ink : Theme.ink2; }
            if root.hint-visible && root.data.hint != "": Hint { text: root.data.hint; color: Theme.ink3; }
        }
    }

    // Settings, as on the Mac: sections in a sidebar, each one scrolls, and
    // Save stays at the bottom. Enter saves, Esc closes without saving.
    export component SettingsWindow inherits Window {
        title: "SkyNet Settings";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        preferred-width: 760px;
        preferred-height: 560px;
        min-width: 640px;
        min-height: 360px;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: keys;
        // The section shown: General, Models, Voice, Safety, Privacy.
        in-out property <int> pane: 0;
        in-out property <string> provider;
        in-out property <string> decider;
        in-out property <int> countdown: 3;
        in-out property <bool> confirmations: true;
        in-out property <bool> at-login;
        in-out property <bool> drive-allowed;
        // The global show/hide shortcut, as typed (checked on Save).
        in-out property <string> show-hotkey;
        // Settings > Voice's microphone test: on for a few seconds, the
        // level 0..1 meanwhile.
        in property <bool> mic-testing;
        in property <float> mic-level;
        in property <string> mic-test-note;
        callback test-mic();
        // Settings > Appearance: System, Light, Dark.
        in-out property <int> theme-index: 0;
        callback theme-changed(int);
        // Background's monitor: "Follow the app", then each monitor.
        in property <[string]> monitor-names;
        in-out property <int> monitor-index: 0;
        // Every key the app keeps (Models > Other API keys), and the one shown.
        in property <[string]> key-names;
        in-out property <int> key-index: 0;
        // The pickers: their rows (the last one "Custom") and the user's picks.
        in property <[string]> planner-names;
        in-out property <int> planner-index;
        callback planner-picked(int);
        in property <[string]> decider-names;
        in-out property <int> decider-index;
        callback decider-picked(int);
        in property <[string]> live-names;
        in-out property <int> live-index;
        callback live-picked(int);
        // The key rows, each under its picker (`providers::Row`).
        in property <KeyRowData> planner-key;
        in property <KeyRowData> decider-key;
        in property <KeyRowData> stt-key;
        in property <KeyRowData> live-key;
        in property <KeyRowData> any-key;
        in property <string> live-note;
        // The keys pasted in those rows and not saved yet: Save settings
        // saves them too, whichever section shows. A row that changes to
        // another provider starts empty.
        in-out property <string> planner-pasted;
        in-out property <string> decider-pasted;
        in-out property <string> stt-pasted;
        in-out property <string> live-pasted;
        in-out property <string> any-pasted;
        property <string> planner-env: root.planner-key.env;
        property <string> decider-env: root.decider-key.env;
        property <string> stt-env: root.stt-key.env;
        property <string> live-env: root.live-key.env;
        property <string> any-env: root.any-key.env;
        changed planner-env => { root.planner-pasted = ""; }
        changed decider-env => { root.decider-pasted = ""; }
        changed stt-env => { root.stt-pasted = ""; }
        changed live-env => { root.live-pasted = ""; }
        changed any-env => { root.any-pasted = ""; }
        property <int> key-saves;
        // The pasted keys are saved, or the window closes: none stays.
        public function clear-pasted() {
            root.planner-pasted = "";
            root.decider-pasted = "";
            root.stt-pasted = "";
            root.live-pasted = "";
            root.any-pasted = "";
            root.key-saves += 1;
        }
        // A picker or a model id changed: the rows follow.
        callback keys-changed();
        changed provider => { root.keys-changed(); }
        changed decider => { root.keys-changed(); }
        changed live-provider => { root.keys-changed(); }
        changed key-index => { root.keys-changed(); }
        callback test-key(string, string);
        callback save-key(string, string) -> bool;
        callback remove-key(string);
        callback forget-key-status(string);
        // The saved speech to text (kept for a custom value), the picker's
        // rows and choice, and an on-device model's line and button.
        in-out property <string> stt;
        in property <[string]> stt-names;
        in-out property <int> stt-index: 0;
        in property <string> stt-status;
        in property <string> stt-action;
        callback stt-changed(int);
        callback stt-act();
        changed stt-index => {
            root.stt-changed(self.stt-index);
            root.keys-changed();
        }
        in-out property <bool> speak;
        in property <[string]> mic-names: ["System default"];
        in-out property <int> mic-index: 0;
        in-out property <string> live-provider;
        in-out property <bool> allow-gemini-live;
        in-out property <bool> allow-openai-live;
        // The chosen Live model's company ("gemini", "openai", "") and what
        // Voice says about it (`live::voice_texts`).
        in property <string> live-company;
        in property <string> live-allow;
        in property <string> live-allow-note;
        in property <string> live-help;
        // Takes back every Live agreement: the next start asks first.
        callback ask-live-again();
        // What the last Save did, next to the button.
        in property <string> save-status;
        callback save();
        callback close();
        callback run-setup();
        in-out property <bool> memory: true;
        callback open-memory();
        callback open-history();
        // Settings > Updates (update_win.rs fills these).
        in property <string> update-version;
        in property <string> update-checked: "Never";
        in property <string> update-status;
        in property <bool> update-can-check: true;
        in property <bool> update-can-install;
        in-out property <bool> update-auto;
        callback check-updates();
        callback install-update();
        callback update-auto-changed(bool);
        property <[string]> panes: ["General", "Models", "Voice", "Safety", "Privacy"];
        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.close();
                    return accept;
                }
                if (e.text == Key.Return) {
                    root.save();
                    return accept;
                }
                reject
            }
            HorizontalLayout {
                // The sections.
                Rectangle {
                    width: 180px;
                    background: Theme.sunken;
                    VerticalLayout {
                        padding: 12px;
                        padding-top: 18px;
                        spacing: 2px;
                        HorizontalLayout {
                            padding-left: 6px;
                            padding-bottom: 14px;
                            spacing: 10px;
                            VerticalLayout { alignment: center; Logo { } }
                            Text { text: "Settings"; font-size: 18px; font-weight: 700; color: Theme.ink; vertical-alignment: center; }
                        }
                        for name[i] in root.panes: NavItem {
                            text: name;
                            selected: i == root.pane;
                            clicked => {
                                root.pane = i;
                                content.viewport-y = 0;
                            }
                        }
                        Rectangle { vertical-stretch: 1; }
                        Text {
                            x: 6px;
                            text: "Built with Slint";
                            font-size: 11px;
                            color: Theme.ink3;
                        }
                    }
                }
                Rectangle { width: 1px; background: Theme.hairline; }
                VerticalLayout {
                    horizontal-stretch: 1;
                    HorizontalLayout {
                        padding-left: 24px;
                        padding-right: 24px;
                        padding-top: 20px;
                        padding-bottom: 4px;
                        Text {
                            text: root.panes[root.pane];
                            font-size: 20px;
                            font-weight: 700;
                            color: Theme.ink;
                        }
                    }
                    content := Scroller {
                        vertical-stretch: 1;
                        VerticalLayout {
                            padding-left: 24px;
                            padding-right: 24px;
                            padding-top: 12px;
                            padding-bottom: 20px;
                            spacing: 12px;
                            alignment: start;
                            // General: Appearance, Startup, Updates.
                            if root.pane == 0: VerticalLayout {
                                spacing: 12px;
                                SectionTitle { text: "APPEARANCE"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 8px;
                                        Segmented {
                                            label: "Theme";
                                            items: ["System", "Light", "Dark"];
                                            current <=> root.theme-index;
                                            changed(i) => { root.theme-changed(i); }
                                        }
                                        Hint { text: "System follows Windows (Settings > Personalization > Colors). Every SkyNet window changes at once."; }
                                    }
                                }
                                SectionTitle { text: "STARTUP"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        Toggle { text: "Start SkyNet when I sign in to Windows"; on <=> root.at-login; }
                                    }
                                }
                                SectionTitle { text: "SHOW / HIDE SHORTCUT"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Field { text <=> root.show-hotkey; placeholder: "Ctrl+Alt+S"; }
                                        Hint {
                                            text: "Shows SkyNet from anywhere, or hides it with History and Memory. Ctrl or Alt plus a letter, a digit or F1-F12, e.g. Ctrl+Alt+S. It changes when you save.";
                                        }
                                    }
                                }
                                SectionTitle { text: "UPDATES"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 10px;
                                        HorizontalLayout {
                                            spacing: 8px;
                                            VerticalLayout {
                                                horizontal-stretch: 1;
                                                spacing: 2px;
                                                Text { text: root.update-version; font-size: 13px; font-weight: 600; color: Theme.ink; wrap: word-wrap; }
                                                Hint { text: "Last checked: " + root.update-checked; }
                                            }
                                            if root.update-can-check: VerticalLayout {
                                                alignment: center;
                                                Button { text: "Check now"; clicked => { root.check-updates(); } }
                                            }
                                            if root.update-can-install: VerticalLayout {
                                                alignment: center;
                                                Button { text: "Install update"; primary: true; clicked => { root.install-update(); } }
                                            }
                                        }
                                        if root.update-can-install: Hint { text: "SkyNet closes while the setup runs. Open it again afterwards."; }
                                        if root.update-status != "": Hint { text: root.update-status; }
                                        Toggle {
                                            text: "Check for updates once a day";
                                            on <=> root.update-auto;
                                            toggled(v) => { root.update-auto-changed(v); }
                                        }
                                        Text {
                                            text: "Asks GitHub for a newer signed release and only tells you; nothing installs without your click.";
                                            font-size: 11px;
                                            color: Theme.ink3;
                                            wrap: word-wrap;
                                        }
                                    }
                                }
                            }
                            // Models: the planner, the safety checker, each with its key; then every key.
                            if root.pane == 1: VerticalLayout {
                                spacing: 12px;
                                SectionTitle { text: "PLANNER"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Picker { label: "Planner"; items: root.planner-names; current <=> root.planner-index; changed(i) => { root.planner-picked(i); } }
                                        Field { text <=> root.provider; placeholder: "vendor:model, e.g. anthropic:claude-sonnet-5-5"; accepted => { root.save(); } }
                                        if root.planner-key.shown: KeyRow {
                                            data: root.planner-key;
                                            value <=> root.planner-pasted;
                                            saves: root.key-saves;
                                            test(e, v) => { root.test-key(e, v); }
                                            save(e, v) => { return root.save-key(e, v); }
                                            remove(e) => { root.remove-key(e); }
                                            forget(e) => { root.forget-key-status(e); }
                                        }
                                    }
                                }
                                SectionTitle { text: "SAFETY CHECKER"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Picker { label: "Safety checker"; items: root.decider-names; current <=> root.decider-index; changed(i) => { root.decider-picked(i); } }
                                        Field { text <=> root.decider; placeholder: "local (no key) or a model"; accepted => { root.save(); } }
                                        if root.decider-key.shown: KeyRow {
                                            data: root.decider-key;
                                            value <=> root.decider-pasted;
                                            saves: root.key-saves;
                                            test(e, v) => { root.test-key(e, v); }
                                            save(e, v) => { return root.save-key(e, v); }
                                            remove(e) => { root.remove-key(e); }
                                            forget(e) => { root.forget-key-status(e); }
                                        }
                                    }
                                }
                                SectionTitle { text: "ALL API KEYS · STORED IN WINDOWS CREDENTIAL MANAGER"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 8px;
                                        Picker { label: "Provider"; items: root.key-names; current <=> root.key-index; }
                                        KeyRow {
                                            data: root.any-key;
                                            value <=> root.any-pasted;
                                            saves: root.key-saves;
                                            test(e, v) => { root.test-key(e, v); }
                                            save(e, v) => { return root.save-key(e, v); }
                                            remove(e) => { root.remove-key(e); }
                                            forget(e) => { root.forget-key-status(e); }
                                        }
                                    }
                                }
                            }
                            // Voice: the microphone, speech to text, replies, Live.
                            if root.pane == 2: VerticalLayout {
                                spacing: 12px;
                                SectionTitle { text: "PUSH TO TALK · HOLD CTRL+SPACE"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Label { text: "Microphone"; }
                                        Picker { label: "Microphone"; items: root.mic-names; current <=> root.mic-index; }
                                        HorizontalLayout {
                                            spacing: 10px;
                                            Button {
                                                text: root.mic-testing ? "Listening…" : "Test microphone";
                                                enabled: !root.mic-testing;
                                                clicked => { root.test-mic(); }
                                            }
                                            // The level: a bar that fills as you speak.
                                            VerticalLayout {
                                                horizontal-stretch: 1;
                                                alignment: center;
                                                Rectangle {
                                                    height: 10px;
                                                    border-radius: 5px;
                                                    background: Theme.sunken;
                                                    Rectangle {
                                                        x: 0;
                                                        width: parent.width * clamp(root.mic-level, 0, 1);
                                                        height: parent.height;
                                                        border-radius: 5px;
                                                        background: Theme.canopy;
                                                        animate width { duration: 80ms; }
                                                    }
                                                }
                                            }
                                        }
                                        if root.mic-test-note != "": Hint { text: root.mic-test-note; }
                                        Hint {
                                            text: "The microphone opens while you hold Ctrl+Space, and stays open while Live is on. A chosen microphone that is unplugged falls back to the system default.";
                                        }
                                        Rectangle { height: 4px; }
                                        Label { text: "Speech to text"; }
                                        Picker { label: "Speech to text"; items: root.stt-names; current <=> root.stt-index; }
                                        Hint {
                                            text: root.stt-index == 5 ? "No voice: Ctrl+Space does not listen."
                                                : root.stt-index < 2 ? "Push-to-talk audio stays on this PC. Your model receives the transcript. Live has a separate permission below."
                                                : root.stt-index < 5 ? "Your voice goes to this cloud service with its key, below, and comes back as the request."
                                                : "Turns what you say into the request.";
                                        }
                                        if root.stt-key.shown: KeyRow {
                                            data: root.stt-key;
                                            value <=> root.stt-pasted;
                                            saves: root.key-saves;
                                            test(e, v) => { root.test-key(e, v); }
                                            save(e, v) => { return root.save-key(e, v); }
                                            remove(e) => { root.remove-key(e); }
                                            forget(e) => { root.forget-key-status(e); }
                                        }
                                        if root.stt-status != "" || root.stt-action != "": HorizontalLayout {
                                            spacing: 8px;
                                            Hint { text: root.stt-status; vertical-alignment: center; horizontal-stretch: 1; }
                                            if root.stt-action != "": Button {
                                                text: root.stt-action;
                                                clicked => { root.stt-act(); }
                                            }
                                        }
                                    }
                                }
                                SectionTitle { text: "SPOKEN REPLIES"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Toggle { text: "Speak replies"; on <=> root.speak; }
                                        Hint {
                                            text: "Off by default. Answers are always written on screen; this reads them out loud too, with the voice Windows has: no key, nothing leaves this PC. Ctrl+Space, Stop or Esc stop it at once.";
                                        }
                                    }
                                }
                                SectionTitle { text: "LIVE"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 6px;
                                        Label { text: "Live model"; }
                                        Picker { label: "Live model"; items: root.live-names; current <=> root.live-index; changed(i) => { root.live-picked(i); } }
                                        Field { text <=> root.live-provider; placeholder: "gemini-live:gemini-4-live or openai-realtime:gpt-realtime-2.1"; accepted => { root.save(); } }
                                        // One permission, the chosen company's own (`live::voice_texts`).
                                        if root.live-company == "gemini": Toggle { text: root.live-allow; on <=> root.allow-gemini-live; }
                                        if root.live-company == "openai": Toggle { text: root.live-allow; on <=> root.allow-openai-live; }
                                        if root.live-company != "": Hint { text: root.live-allow-note; }
                                        Hint { text: root.live-help; }
                                        if root.live-key.shown: KeyRow {
                                            data: root.live-key;
                                            value <=> root.live-pasted;
                                            saves: root.key-saves;
                                            test(e, v) => { root.test-key(e, v); }
                                            save(e, v) => { return root.save-key(e, v); }
                                            remove(e) => { root.remove-key(e); }
                                            forget(e) => { root.forget-key-status(e); }
                                        }
                                        if !root.live-key.shown: Hint { text: root.live-note; }
                                        HorizontalLayout {
                                            alignment: start;
                                            Button { text: "Ask again before using Live"; clicked => { root.ask-live-again(); } }
                                        }
                                    }
                                }
                            }
                            // Safety: confirmations, Drive, the countdown; Background's monitor.
                            if root.pane == 3: VerticalLayout {
                                spacing: 12px;
                                SectionTitle { text: "CONFIRMATIONS AND DRIVE"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 10px;
                                        Toggle { text: "Ask before sending, deleting, paying or entering credentials"; on <=> root.confirmations; }
                                        Toggle {
                                            text: "Allow Drive mode: SkyNet uses your real mouse and keyboard. Move the mouse to take over, Esc twice stops.";
                                            on <=> root.drive-allowed;
                                        }
                                        HorizontalLayout {
                                            spacing: 8px;
                                            Text {
                                                text: "Countdown before the answer is no";
                                                font-size: 13px;
                                                color: Theme.ink;
                                                vertical-alignment: center;
                                                wrap: word-wrap;
                                                horizontal-stretch: 1;
                                            }
                                            Button {
                                                text: "−";
                                                width: 32px;
                                                enabled: root.countdown > 1;
                                                clicked => { root.countdown = max(1, root.countdown - 1); }
                                            }
                                            Text {
                                                text: root.countdown + " s";
                                                font-size: 13px;
                                                color: Theme.ink;
                                                min-width: 36px;
                                                horizontal-alignment: center;
                                                vertical-alignment: center;
                                            }
                                            Button {
                                                text: "+";
                                                width: 32px;
                                                enabled: root.countdown < 10;
                                                clicked => { root.countdown = min(10, root.countdown + 1); }
                                            }
                                        }
                                    }
                                }
                                SectionTitle { text: "BACKGROUND · MONITOR"; }
                                Card {
                                    VerticalLayout {
                                        padding: 8px;
                                        spacing: 2px;
                                        for name[i] in root.monitor-names: Choice {
                                            text: name;
                                            selected: i == root.monitor-index;
                                            clicked => { root.monitor-index = i; }
                                        }
                                        HorizontalLayout {
                                            padding: 6px;
                                            Hint {
                                                text: "Only the app's windows on this monitor are shared. On the whole screen, SkyNet shares the monitor your pointer is on.";
                                            }
                                        }
                                    }
                                }
                            }
                            // Privacy: Memory, notes and History.
                            if root.pane == 4: VerticalLayout {
                                spacing: 12px;
                                SectionTitle { text: "MEMORY, NOTES AND HISTORY"; }
                                Card {
                                    VerticalLayout {
                                        padding: 12px;
                                        spacing: 10px;
                                        Toggle { text: "Memory: remember my recent tasks and stated preferences, on this PC only"; on <=> root.memory; }
                                        HorizontalLayout {
                                            spacing: 8px;
                                            alignment: start;
                                            Button { text: "Memory and app notes…"; clicked => { root.open-memory(); } }
                                            Button { text: "History…"; clicked => { root.open-history(); } }
                                        }
                                    }
                                }
                                SectionTitle { text: "SETUP"; }
                                Card {
                                    HorizontalLayout {
                                        padding: 12px;
                                        spacing: 8px;
                                        Hint {
                                            text: "Walk through the first-run steps again: what is sent, the model, voice and launch at login.";
                                            vertical-alignment: center;
                                            horizontal-stretch: 1;
                                        }
                                        VerticalLayout {
                                            alignment: center;
                                            Button { text: "Run setup again"; clicked => { root.run-setup(); } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Rectangle { height: 1px; background: Theme.hairline; }
                    HorizontalLayout {
                        padding-left: 24px;
                        padding-right: 24px;
                        padding-top: 12px;
                        padding-bottom: 12px;
                        spacing: 8px;
                        Text {
                            text: root.save-status;
                            font-size: 12px;
                            color: Theme.ink2;
                            wrap: word-wrap;
                            vertical-alignment: center;
                            horizontal-stretch: 1;
                        }
                        Button { text: "Close"; reveal: false; clicked => { root.close(); } }
                        Button { text: "Save settings"; primary: true; reveal: false; clicked => { root.save(); } }
                    }
                }
            }
        }
        PickerLayer { }
    }

    // A keycap, for the push-to-talk keys.
    component Keycap inherits Rectangle {
        in property <string> text;
        height: 28px;
        min-width: cap.preferred-width + 18px;
        border-radius: 6px;
        background: Theme.raised;
        border-width: 1px;
        border-color: Theme.hairline-strong;
        drop-shadow-blur: 2px;
        drop-shadow-offset-y: 1px;
        drop-shadow-color: Theme.shadow;
        cap := Text {
            text: root.text;
            font-size: 13px;
            font-weight: 600;
            color: Theme.ink;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
    }

    // An agent CLI signed in on this PC, on the model step.
    export struct AgentRow { name: string, line: string, button: string, selected: bool }

    // First run: Welcome, what is sent, the model and key, voice, then
    // launch at login and Try it. `onboarding.rs` decides; this draws.
    export component Onboarding inherits Window {
        title: "Set up SkyNet";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        // Its steps are laid out for this width: fixed, and a bounded height
        // (no maximize box), so it is never stretched or left half painted.
        min-width: 600px;
        preferred-width: 600px;
        max-width: 600px;
        max-height: 1000px;
        preferred-height: 660px;
        min-height: 420px;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: scope;
        in property <int> step;
        in property <int> steps: 5;
        in property <string> heading;
        in property <string> subtitle;
        in property <string> primary-text;
        in property <bool> can-back;
        in property <[string]> points;
        in property <[string]> providers;
        // Where each provider's tab starts (`onboarding::tab_edges`).
        in property <[float]> provider-edges;
        in-out property <int> provider-index;
        in property <bool> needs-key;
        in property <bool> can-skip;
        in-out property <string> key-value;
        in property <string> key-note;
        in property <[string]> voices;
        in-out property <int> voice-index;
        in property <string> voice-note;
        // The model's key and the voice's key, as rows (`providers::Row`).
        in property <KeyRowData> model-key;
        in property <KeyRowData> voice-key;
        callback voice-changed(int);
        // (Both steps' rows share `key-value`: a key pasted for one voice is
        // never offered to the next.)
        changed voice-index => {
            root.key-value = "";
            root.voice-changed(self.voice-index);
        }
        callback test-key(string, string);
        callback save-key(string, string) -> bool;
        callback remove-key(string);
        callback forget-key-status(string);
        in property <[string]> talk-keys: ["Ctrl", "Space"];
        in-out property <bool> at-login;
        in property <string> error;
        in-out property <bool> confirm-leave;
        in property <string> leave-note;
        in property <[AgentRow]> agents;
        in property <string> agents-note;
        in property <bool> demo-chosen;
        in property <bool> trying;
        in property <string> try-line;
        in property <[string]> planned;
        callback use-agent(int);
        callback check-agents();
        // Detection finished off the UI thread (the app reads its result).
        callback agents-ready();
        callback use-demo();
        callback try-it();
        callback next();
        callback back();
        callback skip-key();
        callback provider-picked(int);
        callback leave();
        // Esc asks to leave (again: keep going); Enter is the step's button.
        scope := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.confirm-leave = !root.confirm-leave;
                    return accept;
                }
                if (e.text == Key.Return && !root.confirm-leave) {
                    root.next();
                    return accept;
                }
                reject
            }
            VerticalLayout {
                // The name and the progress dots.
                HorizontalLayout {
                    padding-left: 32px;
                    padding-right: 32px;
                    padding-top: 20px;
                    padding-bottom: 12px;
                    spacing: 10px;
                    VerticalLayout { alignment: center; Logo { } }
                    Text {
                        text: "SkyNet";
                        font-size: 17px;
                        font-weight: 700;
                        color: Theme.ink;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1; }
                    VerticalLayout {
                        alignment: center;
                        HorizontalLayout {
                            spacing: 6px;
                            for i in root.steps: Rectangle {
                                width: i == root.step ? 22px : 8px;
                                height: 8px;
                                border-radius: 4px;
                                background: i <= root.step ? Theme.canopy : Theme.hairline-strong;
                                animate width, background { duration: 200ms; easing: ease-out; }
                            }
                        }
                    }
                    Text {
                        text: (root.step + 1) + " of " + root.steps;
                        font-size: 12px;
                        color: Theme.ink3;
                        vertical-alignment: center;
                    }
                }
                if root.step == 0: Rectangle {
                    height: 150px;
                    // At 125 % the renderer can leave out the row of pixels where
                    // two stops meet: the stops' own colours lie behind it.
                    background: Theme.hero-2;
                    Rectangle { y: parent.height * 0.6; height: parent.height * 0.4; background: Theme.hero-3; }
                    Rectangle { background: @linear-gradient(180deg, Theme.hero-1 0%, Theme.hero-2 40%, Theme.hero-3 75%, Theme.hero-4 100%); }
                    VerticalLayout {
                        alignment: center;
                        spacing: 10px;
                        HorizontalLayout {
                            alignment: center;
                            Logo { width: 56px; height: 56px; }
                        }
                        Text {
                            text: "You talk. It clicks.";
                            font-size: 15px;
                            font-weight: 600;
                            color: Theme.hero-ink;
                            horizontal-alignment: center;
                        }
                    }
                }
                Scroller {
                    vertical-stretch: 1;
                    VerticalLayout {
                        alignment: start;
                        padding-left: 32px;
                        padding-right: 32px;
                        padding-top: 16px;
                        padding-bottom: 12px;
                        spacing: 14px;
                        Text {
                            text: root.heading;
                            font-size: 24px;
                            font-weight: 700;
                            color: Theme.ink;
                            wrap: word-wrap;
                        }
                        Text {
                            text: root.subtitle;
                            font-size: 14px;
                            color: Theme.ink2;
                            wrap: word-wrap;
                        }
                        // 2. What is sent: the disclosure, point by point.
                        if root.step == 1: VerticalLayout {
                            spacing: 12px;
                            for p[i] in root.points: HorizontalLayout {
                                spacing: 12px;
                                VerticalLayout {
                                    alignment: start;
                                    Rectangle {
                                        width: 22px;
                                        height: 22px;
                                        border-radius: 11px;
                                        background: Theme.canopy-soft;
                                        Text {
                                            text: i + 1;
                                            font-size: 11px;
                                            font-weight: 700;
                                            color: Theme.canopy-ink;
                                            horizontal-alignment: center;
                                            vertical-alignment: center;
                                        }
                                    }
                                }
                                Text {
                                    text: p;
                                    font-size: 13px;
                                    color: Theme.ink;
                                    wrap: word-wrap;
                                    horizontal-stretch: 1;
                                }
                            }
                        }
                        // 3. The model and its key: agents already signed in first.
                        if root.step == 2: VerticalLayout {
                            spacing: 10px;
                            HorizontalLayout {
                                SectionTitle { text: "SIGNED IN ON THIS PC"; vertical-alignment: center; horizontal-stretch: 1; }
                                Button { text: "Check again"; accent-text: true; clicked => { root.check-agents(); } }
                            }
                            if root.agents-note != "": Hint { text: root.agents-note; }
                            for a[i] in root.agents: Card {
                                border-color: a.selected ? Theme.canopy : Theme.hairline;
                                HorizontalLayout {
                                    padding: 12px;
                                    spacing: 10px;
                                    VerticalLayout {
                                        horizontal-stretch: 1;
                                        spacing: 2px;
                                        HorizontalLayout {
                                            spacing: 8px;
                                            alignment: start;
                                            Text { text: a.name; font-size: 13px; font-weight: 600; color: Theme.ink; }
                                            Text { text: "Signed in on this PC"; font-size: 12px; color: Theme.ink3; vertical-alignment: center; }
                                        }
                                        Hint { text: a.line; }
                                    }
                                    VerticalLayout {
                                        alignment: center;
                                        if a.selected: HorizontalLayout {
                                            spacing: 5px;
                                            VerticalLayout { alignment: center; CheckIcon { width: 12px; height: 12px; tint: Theme.landed-ink; } }
                                            Text { text: "Selected"; font-size: 12px; font-weight: 600; color: Theme.landed-ink; vertical-alignment: center; }
                                        }
                                        if !a.selected: Button { text: a.button; clicked => { root.use-agent(i); } }
                                    }
                                }
                            }
                            Text {
                                text: "SkyNet only asks each tool whether it is signed in. It never opens their sign-in files.";
                                font-size: 11px;
                                color: Theme.ink3;
                                wrap: word-wrap;
                            }
                            SectionTitle { text: "MODEL PROVIDER"; }
                            Segmented {
                                label: "Model provider";
                                items: root.providers;
                                edges: root.provider-edges;
                                current <=> root.provider-index;
                                changed(i) => { root.provider-picked(i); }
                            }
                            if root.model-key.shown: KeyRow {
                                data: root.model-key;
                                value <=> root.key-value;
                                hint-visible: false;
                                test(e, v) => { root.test-key(e, v); }
                                save(e, v) => { return root.save-key(e, v); }
                                remove(e) => { root.remove-key(e); }
                                forget(e) => { root.forget-key-status(e); }
                            }
                            Hint { text: root.key-note; }
                            Text {
                                text: "Test key asks the provider for its list of models, once. Nothing else is sent until you ask SkyNet something.";
                                font-size: 12px;
                                color: Theme.ink3;
                                wrap: word-wrap;
                            }
                            if root.demo-chosen: SectionTitle { text: "DEMO MODEL: NO KEY YET"; color: Theme.canopy-ink; }
                            if !root.demo-chosen: HorizontalLayout {
                                alignment: start;
                                Button { text: "No key yet? Use the Demo model"; accent-text: true; clicked => { root.use-demo(); } }
                            }
                        }
                        // 4. Voice.
                        if root.step == 3: VerticalLayout {
                            spacing: 12px;
                            Card {
                                HorizontalLayout {
                                    padding: 14px;
                                    spacing: 8px;
                                    alignment: start;
                                    Text { text: "Hold"; font-size: 15px; font-weight: 600; color: Theme.ink; vertical-alignment: center; }
                                    for k[i] in root.talk-keys: HorizontalLayout {
                                        spacing: 8px;
                                        if i > 0: Text { text: "+"; font-size: 15px; color: Theme.ink2; vertical-alignment: center; }
                                        VerticalLayout { alignment: center; Keycap { text: k; } }
                                    }
                                    Text { text: "to talk, in any app."; font-size: 15px; font-weight: 600; color: Theme.ink; vertical-alignment: center; }
                                }
                            }
                            SectionTitle { text: "SPEECH TO TEXT"; }
                            Segmented {
                                label: "Speech to text";
                                items: root.voices;
                                current <=> root.voice-index;
                            }
                            Hint { text: root.voice-note; }
                            if root.voice-key.shown: KeyRow {
                                data: root.voice-key;
                                value <=> root.key-value;
                                test(e, v) => { root.test-key(e, v); }
                                save(e, v) => { return root.save-key(e, v); }
                                remove(e) => { root.remove-key(e); }
                                forget(e) => { root.forget-key-status(e); }
                            }
                        }
                        // 5. Launch at login, then Try it.
                        if root.step == 4: VerticalLayout {
                            spacing: 12px;
                            Card {
                                VerticalLayout {
                                    padding: 12px;
                                    Toggle { text: "Start SkyNet when I sign in to Windows"; on <=> root.at-login; }
                                }
                            }
                            // Try it: one dry run on this screen, its plan shown here.
                            Card {
                                VerticalLayout {
                                    padding: 12px;
                                    spacing: 8px;
                                    HorizontalLayout {
                                        spacing: 10px;
                                        VerticalLayout {
                                            alignment: center;
                                            Button {
                                                text: root.trying ? "Planning…" : "Try it";
                                                accent-text: true;
                                                enabled: !root.trying;
                                                clicked => { root.try-it(); }
                                            }
                                        }
                                        Hint {
                                            text: "A dry run on this screen: SkyNet looks and plans the steps, and clicks nothing.";
                                            vertical-alignment: center;
                                            horizontal-stretch: 1;
                                        }
                                    }
                                    if root.try-line != "": Text {
                                        text: root.try-line;
                                        font-size: 12px;
                                        font-weight: 600;
                                        color: Theme.ink;
                                        wrap: word-wrap;
                                    }
                                    for p[i] in root.planned: HorizontalLayout {
                                        spacing: 8px;
                                        Text { text: (i + 1) + "."; font-size: 12px; color: Theme.ink3; min-width: 18px; }
                                        Text { text: p; font-size: 12px; font-family: Theme.mono; color: Theme.ink2; wrap: word-wrap; horizontal-stretch: 1; }
                                    }
                                }
                            }
                            Hint {
                                text: "Done opens SkyNet by the tray. Type a request and press Enter; Esc twice stops everything.";
                            }
                        }
                        if root.error != "": Text {
                            text: root.error;
                            font-size: 12px;
                            font-weight: 600;
                            color: Theme.cutaway-ink;
                            wrap: word-wrap;
                        }
                    }
                }
                // Esc or the close box: leave only after a second yes.
                if root.confirm-leave: Rectangle {
                    background: Theme.hold.with-alpha(0.12);
                    HorizontalLayout {
                        padding-left: 32px;
                        padding-right: 32px;
                        padding-top: 10px;
                        padding-bottom: 10px;
                        spacing: 8px;
                        VerticalLayout {
                            alignment: center;
                            horizontal-stretch: 1;
                            Text { text: "Leave setup?"; font-size: 13px; font-weight: 600; color: Theme.ink; }
                            Hint { text: root.leave-note; }
                        }
                        VerticalLayout {
                            alignment: center;
                            Button { text: "Keep going"; reveal: false; clicked => { root.confirm-leave = false; } }
                        }
                        VerticalLayout {
                            alignment: center;
                            Button { text: "Leave"; danger: true; reveal: false; clicked => { root.leave(); } }
                        }
                    }
                }
                Rectangle { height: 1px; background: Theme.hairline; }
                HorizontalLayout {
                    padding-left: 32px;
                    padding-right: 32px;
                    padding-top: 14px;
                    padding-bottom: 14px;
                    spacing: 10px;
                    if root.can-back: Button { text: "Back"; reveal: false; clicked => { root.back(); } }
                    Rectangle { horizontal-stretch: 1; }
                    if root.can-skip: Button { text: "Skip, I'll add it in Settings"; reveal: false; clicked => { root.skip-key(); } }
                    Button { text: root.primary-text; primary: true; reveal: false; clicked => { root.next(); } }
                }
            }
        }
    }

    // Drive mode's consent: what it does, how to stop it. Allow stores it.
    // No key allows it by itself, as in the confirm pill: an Enter typed for
    // another window may land here. Esc is Not now.
    export component DriveConsent inherits Window {
        title: "SkyNet Drive mode";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        // A dialog: fixed width, as tall as its content, no maximize box.
        width: 480px;
        background: Theme.surface;
        default-font-family: Theme.font;
        always-on-top: true;
        forward-focus: keys;
        in property <string> heading;
        in property <[string]> points;
        callback allow();
        callback cancel();
        // `drive::closes`.
        callback closes(string) -> bool;
        // Shown again: no button still has the focus of last time.
        public function shown() {
            keys.focus();
        }
        keys := FocusScope {
            key-pressed(e) => {
                if (root.closes(e.text)) {
                    root.cancel();
                    return accept;
                }
                reject
            }
            VerticalLayout {
                padding: 24px;
                spacing: 14px;
                HorizontalLayout {
                    spacing: 10px;
                    VerticalLayout { alignment: center; Logo { } }
                    Text {
                        text: root.heading;
                        font-size: 18px;
                        font-weight: 700;
                        color: Theme.ink;
                        vertical-alignment: center;
                        wrap: word-wrap;
                        horizontal-stretch: 1;
                    }
                }
                Card {
                    VerticalLayout {
                        padding: 14px;
                        spacing: 10px;
                        for p in root.points: HorizontalLayout {
                            spacing: 10px;
                            VerticalLayout {
                                alignment: start;
                                padding-top: 6px;
                                Rectangle {
                                    width: 6px;
                                    height: 6px;
                                    border-radius: 3px;
                                    background: Theme.canopy;
                                }
                            }
                            Text {
                                text: p;
                                font-size: 13px;
                                color: Theme.ink;
                                wrap: word-wrap;
                                horizontal-stretch: 1;
                            }
                        }
                    }
                }
                HorizontalLayout {
                    spacing: 10px;
                    alignment: end;
                    padding-top: 4px;
                    Button { text: "Not now"; clicked => { root.cancel(); } }
                    Button { text: "Allow Drive"; primary: true; clicked => { root.allow(); } }
                }
            }
        }
    }

    // ---- History, Memory and per-app notes (windows-history) ----

    export struct HistoryRow { id: string, title: string, when: string, state: string, word: string, took: string }
    export struct StepRow { n: string, words: string, line: string, ok: bool }
    export struct NoteApp { label: string, lines: [string] }

    component StateDot inherits Rectangle {
        in property <string> state;
        width: 8px;
        height: 8px;
        border-radius: 4px;
        background: root.state == "active" ? Theme.canopy
            : root.state == "done" ? Theme.landed
            : root.state == "stopped" ? Theme.ink3
            : Theme.sky;
    }

    // A row of a list that can be picked: hover, pressed, selected, and the
    // keyboard (Tab to it, Space or Enter picks it).
    component ListRow inherits Rectangle {
        in property <bool> selected;
        in property <string> label;
        callback clicked;
        border-radius: 8px;
        forward-focus: fs;
        accessible-role: list-item;
        accessible-label: root.label;
        accessible-action-default => { root.clicked(); }
        background: root.selected ? Theme.canopy-soft : ta.pressed ? Theme.pressed : ta.has-hover ? Theme.hover : transparent;
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
        fs := FocusScope {
            focus-on-click: false;
            focus-gained(r) => { Theme.reveal(root.absolute-position.x, root.absolute-position.y, root.height); }
            key-pressed(e) => {
                if (e.text == Key.Return || e.text == " ") {
                    root.clicked();
                    return accept;
                }
                reject
            }
        }
        @children
        if fs.has-focus: Rectangle {
            border-radius: root.border-radius;
            border-width: 2px;
            border-color: Theme.focus;
        }
    }

    // History: past tasks newest first, a page at a time, and one task's actions.
    export component HistoryWindow inherits Window {
        title: "SkyNet History";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        preferred-width: 780px;
        preferred-height: 520px;
        min-width: 640px;
        min-height: 360px;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: search;
        in property <[HistoryRow]> rows;
        in property <string> page-label;
        in property <bool> has-newer;
        in property <bool> has-older;
        in-out property <string> query;
        in property <string> selected;
        in property <string> detail-title;
        in property <string> detail-meta;
        in property <string> detail-notes;
        in property <[StepRow]> steps;
        in property <string> empty-text: "No tasks yet";
        // A task is running: Replay waits.
        in property <bool> busy;
        in property <string> action-status;
        callback search(string);
        callback page(int);
        callback select(string);
        callback replay(string);
        callback copy-log(string);
        callback close();
        FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.close();
                    return accept;
                }
                reject
            }
            HorizontalLayout {
                Rectangle {
                    width: 280px;
                    background: Theme.sunken;
                    VerticalLayout {
                        padding: 12px;
                        spacing: 8px;
                        search := Field {
                            text <=> root.query;
                            placeholder: "Search tasks";
                            changed text => { root.search(self.text); }
                        }
                        Scroller {
                            vertical-stretch: 1;
                            gutter: 11px;
                            VerticalLayout {
                                alignment: start;
                                spacing: 2px;
                                for r in root.rows: ListRow {
                                    height: 48px;
                                    label: r.title + ", " + r.word + ", " + r.when + ", " + r.took;
                                    selected: r.id == root.selected;
                                    clicked => { root.select(r.id); }
                                    HorizontalLayout {
                                        padding-left: 10px;
                                        padding-right: 10px;
                                        spacing: 8px;
                                        VerticalLayout {
                                            alignment: center;
                                            StateDot { state: r.state; }
                                        }
                                        VerticalLayout {
                                            alignment: center;
                                            horizontal-stretch: 1;
                                            Text {
                                                text: r.title;
                                                font-size: 13px;
                                                font-weight: r.id == root.selected ? 600 : 400;
                                                color: Theme.ink;
                                                overflow: elide;
                                            }
                                            Text {
                                                text: r.word + " · " + r.when;
                                                font-size: 11px;
                                                color: r.id == root.selected ? Theme.ink2 : Theme.ink3;
                                                overflow: elide;
                                            }
                                        }
                                        Text {
                                            text: r.took;
                                            font-size: 11px;
                                            color: r.id == root.selected ? Theme.ink2 : Theme.ink3;
                                            vertical-alignment: center;
                                        }
                                    }
                                }
                            }
                        }
                        HorizontalLayout {
                            spacing: 6px;
                            height: 28px;
                            if root.has-newer: Button { text: "‹ Newer"; height: 28px; reveal: false; clicked => { root.page(-1); } }
                            Text {
                                text: root.page-label;
                                font-size: 11px;
                                color: Theme.ink3;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                                horizontal-stretch: 1;
                            }
                            if root.has-older: Button { text: "Older ›"; height: 28px; reveal: false; clicked => { root.page(1); } }
                        }
                    }
                }
                Rectangle { width: 1px; background: Theme.hairline; }
                if root.detail-title == "": VerticalLayout {
                    horizontal-stretch: 1;
                    alignment: center;
                    Text {
                        text: root.empty-text;
                        font-size: 13px;
                        color: Theme.ink2;
                        horizontal-alignment: center;
                    }
                }
                if root.detail-title != "": VerticalLayout {
                    horizontal-stretch: 1;
                    padding: 20px;
                    spacing: 10px;
                    Text {
                        text: root.detail-title;
                        font-size: 17px;
                        font-weight: 700;
                        color: Theme.ink;
                        wrap: word-wrap;
                    }
                    Hint { text: root.detail-meta; }
                    if root.detail-notes != "": Card {
                        HorizontalLayout {
                            padding: 10px;
                            Hint { text: root.detail-notes; }
                        }
                    }
                    SectionTitle { text: root.steps.length == 0 ? "NO ACTIONS" : "ACTIONS"; }
                    Scroller {
                        vertical-stretch: 1;
                        gutter: 14px;
                        VerticalLayout {
                            alignment: start;
                            for s in root.steps: HorizontalLayout {
                                spacing: 10px;
                                padding-top: 6px;
                                padding-bottom: 6px;
                                Text {
                                    text: s.n;
                                    width: 24px;
                                    font-family: Theme.mono;
                                    font-size: 11px;
                                    color: Theme.ink3;
                                    vertical-alignment: center;
                                }
                                VerticalLayout {
                                    horizontal-stretch: 1;
                                    Text {
                                        text: s.words;
                                        font-size: 13px;
                                        color: Theme.ink;
                                        overflow: elide;
                                    }
                                    Text {
                                        text: s.line;
                                        font-family: Theme.mono;
                                        font-size: 11px;
                                        color: Theme.ink3;
                                        overflow: elide;
                                    }
                                }
                                // ("…" stands for actions that are not kept.)
                                if s.n != "…": VerticalLayout {
                                    alignment: center;
                                    accessible-role: image;
                                    accessible-label: s.ok ? "Worked" : "Failed";
                                    if s.ok: CheckIcon { tint: Theme.landed-ink; }
                                    if !s.ok: CrossIcon { tint: Theme.cutaway-ink; }
                                }
                            }
                        }
                    }
                    HorizontalLayout {
                        spacing: 8px;
                        alignment: start;
                        Button {
                            text: "Replay in Dry-run";
                            enabled: !root.busy;
                            reveal: false;
                            clicked => { root.replay(root.selected); }
                        }
                        Button {
                            text: "Copy log";
                            reveal: false;
                            clicked => { root.copy-log(root.selected); }
                        }
                    }
                    if root.action-status != "": Hint { text: root.action-status; }
                }
            }
        }
    }

    // Memory (what is remembered, Clear) and the notes for one app.
    export component MemoryWindow inherits Window {
        title: "SkyNet Memory and Notes";
        icon: @image-url("../../../assets/brand/skynet-mark-64.png");
        preferred-width: 560px;
        preferred-height: 640px;
        min-width: 480px;
        min-height: 360px;
        background: Theme.surface;
        default-font-family: Theme.font;
        forward-focus: keys;
        in property <bool> memory-on: true;
        in property <[string]> preferences;
        in property <[string]> remembered;
        in property <string> memory-status;
        in-out property <bool> confirm-clear;
        callback clear-memory();
        in property <[NoteApp]> note-apps;
        in property <[string]> choices;
        in-out property <int> choice: -1;
        in-out property <string> note-text;
        in property <string> notes-status;
        in property <bool> notes-enabled: true;
        in property <bool> working;
        in-out property <int> edit-app: -1;
        in-out property <int> edit-line: -1;
        in-out property <int> confirm-remove: -1;
        // One note asked about: its app's row and its line.
        in-out property <int> confirm-note-app: -1;
        in-out property <int> confirm-note-line: -1;
        callback add-note(int, string);
        callback save-edit(int, int, string);
        callback remove-app(int);
        callback remove-note(int, int);
        callback refresh();
        callback close();
        function commit() {
            if (root.working) {
            } else if (root.edit-app >= 0) {
                root.save-edit(root.edit-app, root.edit-line, root.note-text);
            } else {
                root.add-note(root.choice, root.note-text);
            }
        }
        // Esc steps back: a question, then an edit, then the window.
        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    if (root.confirm-clear) {
                        root.confirm-clear = false;
                    } else if (root.confirm-remove >= 0) {
                        root.confirm-remove = -1;
                    } else if (root.confirm-note-app >= 0) {
                        root.confirm-note-app = -1;
                    } else if (root.edit-app >= 0) {
                        root.edit-app = -1;
                        root.edit-line = -1;
                        root.note-text = "";
                    } else {
                        root.close();
                    }
                    return accept;
                }
                reject
            }
            Scroller {
                VerticalLayout {
                    padding: 20px;
                    spacing: 12px;
                    alignment: start;
                    HorizontalLayout {
                        spacing: 10px;
                        VerticalLayout { alignment: center; Logo { } }
                        Text { text: "Memory and notes"; font-size: 18px; font-weight: 700; color: Theme.ink; vertical-alignment: center; }
                    }
                    SectionTitle { text: "MEMORY"; }
                    Card {
                        VerticalLayout {
                            padding: 12px;
                            spacing: 6px;
                            Hint {
                                text: root.memory-on
                                    ? "Kept only on this PC, in your local app data. A short summary of your recent tasks and stated preferences goes to the model you picked with each request, so it plans with your context. Turn Memory off in Settings."
                                    : "Memory is off (Settings): nothing new is remembered and nothing is sent.";
                            }
                            if root.preferences.length == 0 && root.remembered.length == 0: Text {
                                text: "Nothing remembered yet.";
                                font-size: 13px;
                                color: Theme.ink3;
                            }
                            for p in root.preferences: Text {
                                text: "Preference · " + p;
                                font-size: 13px;
                                color: Theme.ink;
                                wrap: word-wrap;
                            }
                            for t in root.remembered: Text {
                                text: "Task · " + t;
                                font-size: 13px;
                                color: Theme.ink;
                                overflow: elide;
                            }
                            if root.memory-status != "": Text {
                                text: root.memory-status;
                                font-size: 12px;
                                color: Theme.cutaway-ink;
                                wrap: word-wrap;
                            }
                            if !root.confirm-clear: HorizontalLayout {
                                alignment: end;
                                Button {
                                    text: "Clear memory";
                                    danger: true;
                                    enabled: root.preferences.length > 0 || root.remembered.length > 0;
                                    clicked => { root.confirm-clear = true; }
                                }
                            }
                            if root.confirm-clear: HorizontalLayout {
                                spacing: 8px;
                                Text {
                                    text: "Forget everything SkyNet remembers? This cannot be undone.";
                                    font-size: 12px;
                                    color: Theme.ink;
                                    wrap: word-wrap;
                                    vertical-alignment: center;
                                    horizontal-stretch: 1;
                                }
                                VerticalLayout { alignment: center; Button { text: "Cancel"; clicked => { root.confirm-clear = false; } } }
                                VerticalLayout {
                                    alignment: center;
                                    Button {
                                        text: "Clear";
                                        danger: true;
                                        clicked => {
                                            root.confirm-clear = false;
                                            root.clear-memory();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    SectionTitle { text: "NOTES FOR ONE APP"; }
                    Card {
                        VerticalLayout {
                            padding: 12px;
                            spacing: 8px;
                            Hint {
                                text: "Instructions the model follows in one app only, such as how to sign emails in Outlook. An app's notes are sent only while SkyNet works in that app (Background), never for other apps. They never turn confirmations off.";
                            }
                            if !root.notes-enabled: Text {
                                text: "Notes are off in the brain's config (app_notes = false), so none are sent.";
                                font-size: 12px;
                                color: Theme.hold-ink;
                                wrap: word-wrap;
                            }
                            for app[i] in root.note-apps: VerticalLayout {
                                spacing: 4px;
                                HorizontalLayout {
                                    spacing: 8px;
                                    Text {
                                        text: app.label;
                                        font-size: 13px;
                                        font-weight: 600;
                                        color: Theme.ink;
                                        vertical-alignment: center;
                                        horizontal-stretch: 1;
                                        overflow: elide;
                                    }
                                    if root.confirm-remove != i: Button {
                                        text: "Remove";
                                        danger: true;
                                        height: 28px;
                                        enabled: !root.working;
                                        clicked => {
                                            root.confirm-note-app = -1;
                                            root.confirm-remove = i;
                                        }
                                    }
                                }
                                if root.confirm-remove == i: HorizontalLayout {
                                    spacing: 8px;
                                    Text {
                                        text: "Remove all notes for " + app.label + "?";
                                        font-size: 12px;
                                        color: Theme.ink;
                                        wrap: word-wrap;
                                        vertical-alignment: center;
                                        horizontal-stretch: 1;
                                    }
                                    Button { text: "Cancel"; height: 28px; clicked => { root.confirm-remove = -1; } }
                                    Button {
                                        text: root.working ? "Working…" : "Remove all notes";
                                        danger: true;
                                        height: 28px;
                                        // A command already runs: this one would do nothing.
                                        enabled: !root.working;
                                        clicked => {
                                            root.confirm-remove = -1;
                                            root.remove-app(i);
                                        }
                                    }
                                }
                                for line[j] in app.lines: note-row := HorizontalLayout {
                                    property <bool> asked: root.confirm-note-app == i && root.confirm-note-line == j;
                                    spacing: 8px;
                                    padding-left: 10px;
                                    Text {
                                        text: "• " + line;
                                        font-size: 12px;
                                        color: root.edit-app == i && root.edit-line == j ? Theme.canopy-ink : Theme.ink2;
                                        wrap: word-wrap;
                                        vertical-alignment: center;
                                        horizontal-stretch: 1;
                                    }
                                    if note-row.asked: Text {
                                        text: "Remove this note?";
                                        font-size: 12px;
                                        font-weight: 600;
                                        color: Theme.ink;
                                        vertical-alignment: center;
                                    }
                                    if note-row.asked: Button { text: "Cancel"; height: 26px; clicked => { root.confirm-note-app = -1; } }
                                    if note-row.asked: Button {
                                        text: root.working ? "Working…" : "Yes";
                                        danger: true;
                                        height: 26px;
                                        enabled: !root.working;
                                        clicked => {
                                            root.confirm-note-app = -1;
                                            root.remove-note(i, j);
                                        }
                                    }
                                    if !note-row.asked: Button {
                                        text: "Remove";
                                        danger: true;
                                        height: 26px;
                                        // (Not during an edit: its text would be lost.)
                                        enabled: !root.working && root.edit-app < 0;
                                        clicked => {
                                            root.confirm-remove = -1;
                                            root.confirm-note-app = i;
                                            root.confirm-note-line = j;
                                        }
                                    }
                                    if !note-row.asked: Button {
                                        text: "Edit";
                                        height: 26px;
                                        enabled: !root.working;
                                        clicked => {
                                            root.edit-app = i;
                                            root.edit-line = j;
                                            root.note-text = line;
                                            note.focus();
                                        }
                                    }
                                }
                            }
                            Rectangle { height: 1px; background: Theme.hairline; }
                            if root.edit-app < 0: HorizontalLayout {
                                spacing: 8px;
                                Text {
                                    text: "Running apps";
                                    font-size: 12px;
                                    font-weight: 600;
                                    color: Theme.ink2;
                                    vertical-alignment: center;
                                    horizontal-stretch: 1;
                                }
                                Button { text: "Refresh"; height: 26px; enabled: !root.working; clicked => { root.refresh(); } }
                            }
                            if root.edit-app < 0: Rectangle {
                                height: 128px;
                                border-radius: 8px;
                                background: Theme.sunken;
                                border-width: 1px;
                                border-color: Theme.hairline;
                                Scroller {
                                    VerticalLayout {
                                        alignment: start;
                                        padding: 4px;
                                        padding-right: 12px;
                                        spacing: 1px;
                                        if root.choices.length == 0: Text {
                                            text: root.working ? "Looking for apps…" : "No apps with a window found. Open the app, then Refresh.";
                                            font-size: 12px;
                                            color: Theme.ink3;
                                            wrap: word-wrap;
                                        }
                                        for c[k] in root.choices: ListRow {
                                            height: 30px;
                                            border-radius: 6px;
                                            label: c;
                                            selected: k == root.choice;
                                            clicked => { root.choice = k; }
                                            Text {
                                                x: 8px;
                                                width: parent.width - 16px;
                                                text: c;
                                                font-size: 13px;
                                                font-weight: k == root.choice ? 600 : 400;
                                                color: Theme.ink;
                                                vertical-alignment: center;
                                                overflow: elide;
                                            }
                                        }
                                    }
                                }
                            }
                            HorizontalLayout {
                                spacing: 8px;
                                note := Field {
                                    horizontal-stretch: 1;
                                    text <=> root.note-text;
                                    placeholder: root.edit-app >= 0 ? "Change the note" : "A note for the app you picked";
                                    accepted => { root.commit(); }
                                }
                                if root.edit-app >= 0: Button {
                                    text: "Cancel";
                                    height: 38px;
                                    clicked => {
                                        root.edit-app = -1;
                                        root.edit-line = -1;
                                        root.note-text = "";
                                    }
                                }
                                Button {
                                    text: root.working ? "Working…" : root.edit-app >= 0 ? "Save change" : "Add note";
                                    primary: true;
                                    height: 38px;
                                    enabled: !root.working && root.note-text != "";
                                    clicked => { root.commit(); }
                                }
                            }
                            if root.notes-status != "": Text {
                                text: root.notes-status;
                                font-size: 12px;
                                color: Theme.cutaway-ink;
                                wrap: word-wrap;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Signs outside Segoe UI were drawn as nothing (a picker with no arrow,
    /// History with no result): only characters that font has go in a text,
    /// anything else is an `Icon`.
    #[test]
    fn texts_use_only_characters_the_font_has() {
        let source = include_str!("ui.rs");
        let has = "\u{2026}\u{b7}\u{2022}\u{2013}\u{2014}\u{2039}\u{203a}\u{2212}\u{201c}\u{201d}";
        for (n, line) in source.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with("//")) {
            let odd: String = line.chars().filter(|c| !c.is_ascii() && !has.contains(*c)).collect();
            assert!(odd.is_empty(), "ui.rs line {}: {odd}", n + 1);
        }
        assert!(source.contains("out property <string> font: \"Segoe UI\";"), "a font of Windows 10 and 11");
    }
}
