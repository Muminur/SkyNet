//! The app's windows, in Slint: the popover, the confirm pill, the
//! disclosure, Drive mode's consent and Settings. One look across them (`Theme`), taken from the
//! Mac app: the orange canopy accent, ink greys, rounded cards, a segmented
//! mode switch and a countdown ring. Light and dark follow Windows.

slint::slint! {
    export global Theme {
        in-out property <bool> dark;
        out property <color> canopy: root.dark ? rgb(255,114,70) : rgb(255,98,51);
        out property <color> canopy-hi: root.dark ? rgb(255,156,115) : rgb(255,143,97);
        out property <color> canopy-deep: root.dark ? rgb(240,88,43) : rgb(227,74,28);
        out property <color> canopy-soft: root.dark ? rgba(255,114,70,0.161) : rgba(255,98,51,0.122);
        out property <color> hold: root.dark ? rgb(255,187,46) : rgb(242,166,0);
        out property <color> landed: root.dark ? rgb(56,201,139) : rgb(31,169,113);
        out property <color> cutaway: root.dark ? rgb(255,85,119) : rgb(227,54,90);
        out property <color> sky: root.dark ? rgb(126,175,255) : rgb(94,155,255);
        out property <color> ink: root.dark ? rgb(243,244,247) : rgb(21,23,28);
        out property <color> ink2: root.dark ? rgb(164,169,181) : rgb(90,96,108);
        out property <color> ink3: root.dark ? rgb(109,115,128) : rgb(140,145,156);
        out property <color> hairline: root.dark ? rgba(255,255,255,0.090) : rgba(21,23,28,0.102);
        out property <color> hairline-strong: root.dark ? rgba(255,255,255,0.161) : rgba(21,23,28,0.161);
        out property <color> surface: root.dark ? rgb(29,31,38) : rgb(255,255,255);
        out property <color> sunken: root.dark ? rgb(21,23,28) : rgb(242,243,245);
        out property <color> raised: root.dark ? rgb(42,45,54) : rgb(255,255,255);
        out property <color> hover: root.dark ? rgba(255,255,255,0.078) : rgba(21,23,28,0.059);
        out property <string> font: "Segoe UI Variable Text";
    }

    export struct Row { title: string, state: string }

    // One turn of a Live conversation: "You" or "SkyNet"; done: final words.
    export struct LiveTurn { who: string, text: string, done: bool }

    // The SkyNet drop: a tip at the top left, a round body at the bottom right.
    component Logo inherits Rectangle {
        width: 22px;
        height: 22px;
        Path {
            width: 100%;
            height: 100%;
            viewbox-width: 24;
            viewbox-height: 24;
            commands: "M 1 1 L 13.5 4.6 A 8.6 8.6 0 1 1 4.6 13.5 Z";
            fill: @linear-gradient(135deg, rgb(255,143,97) 0%, rgb(255,98,51) 55%, rgb(227,74,28) 100%);
        }
        Rectangle {
            x: parent.width * 0.28;
            y: parent.height * 0.34;
            width: parent.width * 0.2;
            height: parent.height * 0.13;
            border-radius: self.height / 2;
            background: rgba(255,255,255,0.400);
        }
    }

    component Button inherits Rectangle {
        in property <string> text;
        in property <bool> primary;
        in property <bool> danger;
        in property <bool> accent-text;
        in property <bool> enabled: true;
        callback clicked;
        height: 32px;
        min-width: label.preferred-width + 28px;
        border-radius: 8px;
        opacity: root.enabled ? 1 : 0.45;
        background: root.primary
            ? (ta.pressed ? Theme.canopy-deep : ta.has-hover ? Theme.canopy-hi : Theme.canopy)
            : (ta.pressed ? Theme.hairline-strong : ta.has-hover ? Theme.hover : Theme.sunken);
        animate background { duration: 120ms; }
        label := Text {
            text: root.text;
            font-family: Theme.font;
            font-size: 13px;
            font-weight: 600;
            color: root.primary ? rgb(255,255,255) : root.danger ? Theme.cutaway : root.accent-text ? Theme.canopy : Theme.ink;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
        ta := TouchArea {
            enabled: root.enabled;
            mouse-cursor: root.enabled ? pointer : default;
            clicked => { root.clicked(); }
        }
    }

    component Field inherits Rectangle {
        in property <string> placeholder;
        in-out property <string> text;
        in property <bool> secret;
        in property <length> font-size: 13px;
        callback accepted(string);
        forward-focus: input;
        height: 38px;
        border-radius: 8px;
        background: Theme.sunken;
        border-width: 1px;
        border-color: input.has-focus ? Theme.canopy : Theme.hairline;
        animate border-color { duration: 150ms; }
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
            accepted => { root.accepted(self.text); }
        }
    }

    component Segmented inherits Rectangle {
        in property <[string]> items;
        in-out property <int> current;
        callback changed(int);
        property <length> seg: (self.width - 6px) / max(1, root.items.length);
        height: 36px;
        border-radius: 10px;
        background: Theme.sunken;
        Rectangle {
            visible: root.current >= 0;
            x: 3px + root.current * root.seg;
            y: 3px;
            width: root.seg;
            height: parent.height - 6px;
            border-radius: 8px;
            background: Theme.raised;
            drop-shadow-blur: 6px;
            drop-shadow-offset-y: 1px;
            drop-shadow-color: Theme.dark ? rgba(0,0,0,0.400) : rgba(21,23,28,0.122);
            animate x { duration: 220ms; easing: ease-out; }
        }
        for item[i] in root.items: TouchArea {
            x: 3px + i * root.seg;
            y: 0;
            width: root.seg;
            height: parent.height;
            mouse-cursor: pointer;
            clicked => {
                root.current = i;
                root.changed(i);
            }
            Text {
                width: parent.width;
                height: parent.height;
                text: item;
                font-family: Theme.font;
                font-size: 13px;
                font-weight: i == root.current ? 650 : 500;
                color: i == root.current ? Theme.ink : Theme.ink2;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
        }
    }

    // A drop-down list: the chosen item; a click opens the others.
    component Picker inherits Rectangle {
        in property <[string]> items;
        in-out property <int> current;
        height: 38px;
        border-radius: 8px;
        background: open.has-hover ? Theme.hover : Theme.sunken;
        border-width: 1px;
        border-color: Theme.hairline;
        Text {
            x: 12px;
            width: parent.width - 44px;
            height: parent.height;
            text: root.items[root.current];
            font-family: Theme.font;
            font-size: 13px;
            color: Theme.ink;
            vertical-alignment: center;
            overflow: elide;
        }
        Text {
            x: parent.width - 28px;
            width: 16px;
            height: parent.height;
            text: "▾";
            font-size: 12px;
            color: Theme.ink2;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
        open := TouchArea {
            mouse-cursor: pointer;
            clicked => { list.show(); }
        }
        list := PopupWindow {
            x: 0;
            y: root.height + 4px;
            width: root.width;
            Rectangle {
                border-radius: 8px;
                background: Theme.raised;
                border-width: 1px;
                border-color: Theme.hairline-strong;
                drop-shadow-blur: 12px;
                drop-shadow-offset-y: 2px;
                drop-shadow-color: Theme.dark ? rgba(0,0,0,0.500) : rgba(21,23,28,0.161);
                VerticalLayout {
                    padding: 4px;
                    for item[i] in root.items: Rectangle {
                        height: 32px;
                        border-radius: 6px;
                        background: row.has-hover ? Theme.hover : transparent;
                        row := TouchArea {
                            mouse-cursor: pointer;
                            clicked => { root.current = i; }
                        }
                        Text {
                            x: 10px;
                            width: parent.width - 20px;
                            height: parent.height;
                            text: item;
                            font-family: Theme.font;
                            font-size: 13px;
                            font-weight: i == root.current ? 650 : 500;
                            color: i == root.current ? Theme.canopy : Theme.ink;
                            vertical-alignment: center;
                            overflow: elide;
                        }
                    }
                }
            }
        }
    }

    component Toggle inherits Rectangle {
        in property <string> text;
        in-out property <bool> on;
        // Only a click: setting `on` from code is not a flip.
        callback toggled(bool);
        min-height: 30px;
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
                    background: root.on ? Theme.canopy : Theme.hairline-strong;
                    animate background { duration: 150ms; }
                    Rectangle {
                        x: root.on ? 21px : 3px;
                        y: 3px;
                        width: 16px;
                        height: 16px;
                        border-radius: 8px;
                        background: rgb(255,255,255);
                        drop-shadow-blur: 2px;
                        drop-shadow-color: rgba(0,0,0,0.200);
                        animate x { duration: 160ms; easing: ease-out; }
                    }
                    TouchArea {
                        mouse-cursor: pointer;
                        clicked => {
                            root.on = !root.on;
                            root.toggled(root.on);
                        }
                    }
                }
            }
        }
    }

    component Card inherits Rectangle {
        border-radius: 10px;
        background: Theme.dark ? rgba(255,255,255,0.039) : rgba(21,23,28,0.031);
        border-width: 1px;
        border-color: Theme.hairline;
    }

    component SectionTitle inherits Text {
        font-family: Theme.font;
        font-size: 11px;
        font-weight: 650;
        color: Theme.ink3;
        letter-spacing: 0.4px;
    }

    // One choice of a list: a radio dot and its text.
    component Choice inherits Rectangle {
        in property <string> text;
        in property <bool> selected;
        callback clicked;
        min-height: 30px;
        border-radius: 6px;
        background: ta.has-hover ? Theme.hover : transparent;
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
                    border-color: root.selected ? Theme.canopy : Theme.hairline-strong;
                    background: Theme.surface;
                }
            }
            Text {
                text: root.text;
                font-family: Theme.font;
                font-size: 13px;
                color: Theme.ink;
                vertical-alignment: center;
                overflow: elide;
                horizontal-stretch: 1;
            }
        }
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
    }

    // A task: its title, a state chip, and Stop while it runs.
    component TaskCard inherits Card {
        in property <string> title;
        in property <string> state;
        callback stop();
        property <color> tint: root.state == "active" ? Theme.canopy
            : root.state == "done" ? Theme.landed
            : root.state == "stopped" ? Theme.ink3
            : Theme.sky;
        property <string> word: root.state == "active" ? "Working"
            : root.state == "done" ? "Done"
            : root.state == "stopped" ? "Stopped"
            : root.state == "queued" ? "Queued" : root.state;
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
            Text {
                text: root.title;
                font-family: Theme.font;
                font-size: 13px;
                font-weight: root.state == "active" ? 650 : 500;
                color: root.state == "stopped" ? Theme.ink2 : Theme.ink;
                overflow: elide;
                vertical-alignment: center;
                horizontal-stretch: 1;
            }
            VerticalLayout {
                alignment: center;
                Rectangle {
                    height: 22px;
                    width: chip.preferred-width + 16px;
                    border-radius: 11px;
                    background: root.tint.with-alpha(0.14);
                    chip := Text {
                        text: root.word;
                        font-family: Theme.font;
                        font-size: 11px;
                        font-weight: 650;
                        color: root.tint;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                }
            }
            if root.state == "active": Button {
                text: "Stop";
                danger: true;
                height: 28px;
                clicked => { root.stop(); }
            }
        }
    }

    export component Popover inherits Window {
        title: "SkyNet";
        width: 400px;
        preferred-height: 560px;
        min-height: 420px;
        no-frame: true;
        always-on-top: true;
        background: Theme.surface;
        default-font-family: Theme.font;
        in property <string> status: "Starting";
        in property <string> message;
        in property <[Row]> tasks;
        in-out property <int> mode-index: 0;
        in-out property <string> app-name;
        in-out property <bool> live;
        in property <bool> talking;
        // Live: Starting, Listening and watching, or empty.
        in property <string> live-detail;
        // The last few turns of the Live conversation.
        in property <[LiveTurn]> transcript;
        callback live-toggled(bool);
        callback ask(string);
        callback stop();
        callback mode-changed(int);
        callback app-changed(string);
        callback open-settings();
        callback open-history();
        callback hide-me();
        property <color> status-tint: root.status == "Offline" ? Theme.cutaway
            : root.status == "Waiting for you" ? Theme.hold
            : (root.status == "Thinking" || root.status == "Working" || root.status == "Acting") ? Theme.canopy
            : (root.status == "Paused" || root.status == "Stopped" || root.status == "Starting") ? Theme.ink3
            : Theme.landed;
        Rectangle {
            border-width: 1px;
            border-color: Theme.hairline-strong;
        }
        FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.hide-me();
                    return accept;
                }
                reject
            }
            VerticalLayout {
                padding: 16px;
                spacing: 12px;
                // Header: the drop, the name, the state, Settings.
                HorizontalLayout {
                    spacing: 10px;
                    Logo { }
                    Text {
                        text: "SkyNet";
                        font-size: 17px;
                        font-weight: 700;
                        color: Theme.ink;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1; }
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
                            text: root.talking ? "Listening" : root.status;
                            font-size: 12px;
                            font-weight: 600;
                            color: Theme.ink2;
                            vertical-alignment: center;
                        }
                    }
                    gear := TouchArea {
                        width: 28px;
                        mouse-cursor: pointer;
                        clicked => { root.open-settings(); }
                        Rectangle {
                            border-radius: 6px;
                            background: gear.has-hover ? Theme.hover : transparent;
                        }
                        Text {
                            text: "⚙";
                            font-size: 16px;
                            color: Theme.ink2;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                    }
                }
                ask-field := Field {
                    height: 46px;
                    font-size: 14px;
                    placeholder: root.talking ? "Listening… let go of Ctrl+Space to send"
                        : root.live ? "Live: just talk, SkyNet listens"
                        : "Ask SkyNet, or hold Ctrl+Space to talk";
                    accepted(text) => {
                        root.ask(text);
                        self.text = "";
                    }
                }
                if root.talking: Rectangle {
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
                        }
                    }
                }
                Segmented {
                    items: ["Dry-run", "Background", "Guide", "Drive"];
                    current <=> root.mode-index;
                    changed(i) => { root.mode-changed(i); }
                }
                Toggle {
                    text: "Live: talk and SkyNet acts while you speak";
                    on <=> root.live;
                    toggled(v) => { root.live-toggled(v); }
                }
                if root.live && root.live-detail != "": Text {
                    text: root.live-detail;
                    font-size: 12px;
                    color: Theme.ink2;
                }
                if root.transcript.length > 0: Card {
                    height: lines.height;
                    lines := Flickable {
                        height: min(turns.preferred-height, 150px);
                        viewport-height: turns.preferred-height;
                        // The newest turn in view.
                        viewport-y: min(0px, self.height - turns.preferred-height);
                        turns := VerticalLayout {
                            padding: 10px;
                            spacing: 4px;
                            for t in root.transcript: HorizontalLayout {
                                spacing: 8px;
                                Text {
                                    text: t.who;
                                    width: 44px;
                                    font-size: 12px;
                                    font-weight: 650;
                                    color: t.who == "You" ? Theme.ink2 : Theme.canopy;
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
                Text {
                    text: root.mode-index == 0 ? "Plans and shows each step. Nothing is clicked or typed."
                        : root.mode-index == 1 ? "Works inside the app you pick. Your pointer stays put."
                        : root.mode-index == 2 ? "Points and explains. You do the clicking."
                        : "Uses your real mouse and keyboard. Move the mouse to take over.";
                    font-size: 12px;
                    color: Theme.ink2;
                    wrap: word-wrap;
                }
                if root.mode-index == 1: Field {
                    placeholder: "Which app? (e.g. Notepad), then Enter";
                    text: root.app-name;
                    accepted(t) => { root.app-changed(t); }
                }
                if root.message != "": Rectangle {
                    border-radius: 8px;
                    background: Theme.hold.with-alpha(0.12);
                    min-height: msg.preferred-height + 16px;
                    msg := Text {
                        x: 10px;
                        width: parent.width - 20px;
                        text: root.message;
                        font-size: 12px;
                        color: Theme.ink;
                        wrap: word-wrap;
                        vertical-alignment: center;
                    }
                }
                Rectangle { height: 1px; background: Theme.hairline; }
                SectionTitle { text: root.tasks.length == 0 ? "NOTHING YET" : "TASKS"; }
                if root.tasks.length == 0: Text {
                    text: "Type a request above and press Enter. Dry-run is on, so nothing is clicked.";
                    font-size: 12px;
                    color: Theme.ink3;
                    wrap: word-wrap;
                }
                Flickable {
                    vertical-stretch: 1;
                    min-height: 120px;
                    VerticalLayout {
                        alignment: start;
                        spacing: 8px;
                        for t in root.tasks: TaskCard {
                            title: t.title;
                            state: t.state;
                            stop => { root.stop(); }
                        }
                    }
                }
                HorizontalLayout {
                    spacing: 6px;
                    Text {
                        text: "Hold";
                        font-size: 11px;
                        color: Theme.ink3;
                        vertical-alignment: center;
                    }
                    VerticalLayout {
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
                                font-family: "Cascadia Mono";
                                font-size: 10px;
                                color: Theme.ink2;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                        }
                    }
                    Text {
                        text: "to talk · Esc twice stops everything";
                        font-size: 11px;
                        color: Theme.ink3;
                        vertical-alignment: center;
                        horizontal-stretch: 1;
                        overflow: elide;
                    }
                    Button { text: "History"; clicked => { root.open-history(); } }
                    Button {
                        text: "Stop";
                        danger: true;
                        clicked => { root.stop(); }
                    }
                }
            }
        }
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
            font-family: "Cascadia Mono";
            font-size: 11px;
            font-weight: 700;
            color: Theme.ink;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
    }

    export component ConfirmPill inherits Window {
        title: "SkyNet asks";
        preferred-width: 460px;
        preferred-height: 56px;
        no-frame: true;
        always-on-top: true;
        background: Theme.surface;
        default-font-family: Theme.font;
        in property <string> summary;
        in property <int> seconds;
        in property <float> fraction: 1;
        callback cancel();
        callback now();
        callback hover(bool);
        Rectangle {
            border-width: 1px;
            border-color: Theme.hairline-strong;
            border-radius: 0;
        }
        ta := TouchArea {
            width: 100%;
            height: 100%;
            changed has-hover => { root.hover(self.has-hover); }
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
                Text {
                    text: root.summary;
                    font-size: 13px;
                    font-weight: 650;
                    color: Theme.ink;
                    vertical-alignment: center;
                    overflow: elide;
                    horizontal-stretch: 1;
                }
                Text {
                    text: "in " + root.seconds + " s";
                    font-size: 12px;
                    color: Theme.ink2;
                    vertical-alignment: center;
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
                    Button { text: "Now"; accent-text: true; clicked => { root.now(); } }
                }
        }
    }

    export component Disclosure inherits Window {
        title: "Welcome to SkyNet";
        width: 560px;
        background: Theme.surface;
        default-font-family: Theme.font;
        in property <string> heading;
        in property <[string]> points;
        callback accept();
        callback quit();
        VerticalLayout {
            Rectangle {
                height: 120px;
                background: @linear-gradient(180deg, rgb(141,179,236) 0%, rgb(201,211,234) 40%, rgb(246,201,168) 75%, rgb(244,162,124) 100%);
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
                            color: rgb(21,23,28);
                            vertical-alignment: center;
                        }
                    }
                    Text {
                        text: "You talk. It clicks.";
                        font-size: 13px;
                        color: rgba(21,23,28,0.702);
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
                                color: Theme.canopy;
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

    export component SettingsWindow inherits Window {
        title: "SkyNet Settings";
        width: 520px;
        background: Theme.surface;
        default-font-family: Theme.font;
        in-out property <string> provider;
        in-out property <string> decider;
        in-out property <int> countdown: 3;
        in-out property <bool> confirmations: true;
        in-out property <bool> at-login;
        in-out property <bool> drive-allowed;
        // Private mode's monitor: "Follow the app", then each monitor.
        in property <[string]> monitor-names;
        in-out property <int> monitor-index: 0;
        in property <[string]> key-names;
        in property <string> key-status;
        in-out property <int> key-index: 0;
        in-out property <string> key-value;
        in-out property <string> stt;
        in-out property <bool> speak;
        in property <[string]> mic-names: ["System default"];
        in-out property <int> mic-index: 0;
        in-out property <string> live-provider;
        callback save();
        callback save-key(int, string);
        callback delete-key(int);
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
        VerticalLayout {
            padding: 20px;
            spacing: 14px;
            HorizontalLayout {
                spacing: 10px;
                Logo { }
                Text { text: "Settings"; font-size: 18px; font-weight: 700; color: Theme.ink; vertical-alignment: center; }
            }
            SectionTitle { text: "MODEL"; }
            Card {
                VerticalLayout {
                    padding: 12px;
                    spacing: 8px;
                    Text { text: "Planner"; font-size: 12px; color: Theme.ink2; }
                    Field { text <=> root.provider; placeholder: "vendor:model, e.g. anthropic:claude-sonnet-5-5"; }
                    Text { text: "Safety checker"; font-size: 12px; color: Theme.ink2; }
                    Field { text <=> root.decider; placeholder: "local (no key) or a model"; }
                }
            }
            SectionTitle { text: "API KEYS · STORED IN WINDOWS CREDENTIAL MANAGER"; }
            Card {
                VerticalLayout {
                    padding: 12px;
                    spacing: 10px;
                    Segmented {
                        items: root.key-names;
                        current <=> root.key-index;
                    }
                    HorizontalLayout {
                        spacing: 8px;
                        Field {
                            horizontal-stretch: 1;
                            secret: true;
                            text <=> root.key-value;
                            placeholder: "Paste the key";
                        }
                        Button {
                            text: "Save";
                            primary: true;
                            height: 38px;
                            clicked => {
                                root.save-key(root.key-index, root.key-value);
                                root.key-value = "";
                            }
                        }
                        Button { text: "Remove"; height: 38px; clicked => { root.delete-key(root.key-index); } }
                    }
                    Text { text: root.key-status; font-size: 12px; color: Theme.ink2; wrap: word-wrap; }
                }
            }
            SectionTitle { text: "VOICE · HOLD CTRL+SPACE TO TALK"; }
            Card {
                VerticalLayout {
                    padding: 12px;
                    spacing: 8px;
                    Text { text: "Microphone"; font-size: 12px; color: Theme.ink2; }
                    Picker { items: root.mic-names; current <=> root.mic-index; }
                    Text {
                        text: "The microphone opens while you hold Ctrl+Space, and stays open while Live is on. A chosen microphone that is unplugged falls back to the system default.";
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                    }
                    Text { text: "Speech to text"; font-size: 12px; color: Theme.ink2; }
                    Field { text <=> root.stt; placeholder: "parakeet:v3 (on this PC) or openai:gpt-4o-mini-transcribe"; }
                    Toggle { text: "Speak replies"; on <=> root.speak; }
                    Text {
                        text: "Off by default. Answers are always written on screen; this reads them out loud too, with the voice Windows has: no key, nothing leaves your computer. Ctrl+Space, Stop or Esc stop it at once.";
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                    }
                    Text { text: "Live model"; font-size: 12px; color: Theme.ink2; }
                    Field { text <=> root.live-provider; placeholder: "gemini-live:gemini-4-live or openai-realtime:gpt-realtime-2.1"; }
                    Text {
                        text: "Live streams your voice and the screen to this model (its key above) and answers in its own voice when Speak replies is on. Gemini Live, OpenAI Realtime, or fake:fixture to try it offline.";
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                    }
                }
            }
            SectionTitle { text: "SAFETY"; }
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
                            horizontal-stretch: 1;
                        }
                        Button { text: "−"; width: 32px; clicked => { root.countdown = max(1, root.countdown - 1); } }
                        Text {
                            text: root.countdown + " s";
                            font-family: "Cascadia Mono";
                            font-size: 13px;
                            color: Theme.ink;
                            min-width: 36px;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        Button { text: "+"; width: 32px; clicked => { root.countdown = min(10, root.countdown + 1); } }
                    }
                }
            }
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
            SectionTitle { text: "PRIVATE MODE · MONITOR"; }
            Card {
                VerticalLayout {
                    padding: 8px;
                    spacing: 2px;
                    for name[i] in root.monitor-names: Choice {
                        text: name;
                        selected: i == root.monitor-index;
                        clicked => { root.monitor-index = i; }
                    }
                    Text {
                        text: "Only the app's windows on this monitor are shared. On the whole screen, SkyNet shares the monitor your pointer is on.";
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                    }
                }
            }
            SectionTitle { text: "STARTUP"; }
            Card {
                VerticalLayout {
                    padding: 12px;
                    Toggle { text: "Start SkyNet when I sign in to Windows"; on <=> root.at-login; }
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
                            Text { text: root.update-version; font-size: 13px; font-weight: 650; color: Theme.ink; }
                            Text { text: "Last checked: " + root.update-checked; font-size: 12px; color: Theme.ink2; }
                        }
                        if root.update-can-check: VerticalLayout {
                            alignment: center;
                            Button { text: "Check now"; clicked => { root.check-updates(); } }
                        }
                        if root.update-can-install: VerticalLayout {
                            alignment: center;
                            Button { text: "Install and restart"; primary: true; clicked => { root.install-update(); } }
                        }
                    }
                    if root.update-status != "": Text {
                        text: root.update-status;
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                    }
                    Toggle {
                        text: "Check for updates once a day";
                        on <=> root.update-auto;
                        changed on => { root.update-auto-changed(self.on); }
                    }
                    Text {
                        text: "Asks GitHub for a newer signed release and only tells you; nothing installs without your click.";
                        font-size: 11px;
                        color: Theme.ink3;
                        wrap: word-wrap;
                    }
                }
            }
            HorizontalLayout {
                alignment: space-between;
                Text {
                    text: "Built with Slint";
                    font-size: 11px;
                    color: Theme.ink3;
                    vertical-alignment: center;
                }
                HorizontalLayout {
                    spacing: 8px;
                    Button { text: "Run setup again"; clicked => { root.run-setup(); } }
                    Button { text: "Save settings"; primary: true; clicked => { root.save(); } }
                }
            }
        }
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
        drop-shadow-color: Theme.dark ? rgba(0,0,0,0.400) : rgba(21,23,28,0.122);
        cap := Text {
            text: root.text;
            font-size: 13px;
            font-weight: 650;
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
        width: 600px;
        height: 660px;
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
        in-out property <int> provider-index;
        in property <bool> needs-key;
        in property <bool> can-skip;
        in-out property <string> key-value;
        in property <string> key-note;
        in property <[string]> voices;
        in-out property <int> voice-index;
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
        scope := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape) {
                    root.confirm-leave = !root.confirm-leave;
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
                    Logo { }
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
                    background: @linear-gradient(180deg, rgb(141,179,236) 0%, rgb(201,211,234) 40%, rgb(246,201,168) 75%, rgb(244,162,124) 100%);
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
                            color: rgba(21,23,28,0.800);
                            horizontal-alignment: center;
                        }
                    }
                }
                Flickable {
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
                                            color: Theme.canopy;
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
                            if root.agents-note != "": Text {
                                text: root.agents-note;
                                font-size: 12px;
                                color: Theme.ink2;
                                wrap: word-wrap;
                            }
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
                                            Text { text: a.name; font-size: 13px; font-weight: 650; color: Theme.ink; }
                                            Text { text: "Signed in on this PC"; font-size: 12px; color: Theme.ink3; vertical-alignment: center; }
                                        }
                                        Text { text: a.line; font-size: 12px; color: Theme.ink2; wrap: word-wrap; }
                                    }
                                    VerticalLayout {
                                        alignment: center;
                                        if a.selected: Text { text: "Selected"; font-size: 12px; font-weight: 650; color: Theme.landed; }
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
                                items: root.providers;
                                current <=> root.provider-index;
                                changed(i) => { root.provider-picked(i); }
                            }
                            if root.needs-key: Field {
                                secret: true;
                                text <=> root.key-value;
                                placeholder: "Paste the API key";
                                accepted => { root.next(); }
                            }
                            Text {
                                text: root.key-note;
                                font-size: 12px;
                                color: Theme.ink2;
                                wrap: word-wrap;
                            }
                            Text {
                                text: "Only the format is checked here. Nothing is sent until you ask SkyNet something.";
                                font-size: 12px;
                                color: Theme.ink3;
                                wrap: word-wrap;
                            }
                            if root.demo-chosen: SectionTitle { text: "DEMO MODEL: NO KEY YET"; color: Theme.canopy; }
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
                                items: root.voices;
                                current <=> root.voice-index;
                            }
                            Text {
                                text: root.voice-index == 0
                                    ? "Parakeet v3 turns your voice into text on this computer. The audio is not sent anywhere."
                                    : "SkyNet does not listen. Turn voice on later in Settings > Voice.";
                                font-size: 12px;
                                color: Theme.ink2;
                                wrap: word-wrap;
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
                                            Button { text: root.trying ? "Planning..." : "Try it"; accent-text: true; clicked => { root.try-it(); } }
                                        }
                                        Text {
                                            text: "A dry run on this screen: SkyNet looks and plans the steps, and clicks nothing.";
                                            font-size: 12px;
                                            color: Theme.ink2;
                                            wrap: word-wrap;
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
                                        Text { text: p; font-size: 12px; font-family: "Cascadia Mono"; color: Theme.ink2; wrap: word-wrap; horizontal-stretch: 1; }
                                    }
                                }
                            }
                            Text {
                                text: "Done opens SkyNet by the tray. Type a request and press Enter; Esc twice stops everything.";
                                font-size: 12px;
                                color: Theme.ink2;
                                wrap: word-wrap;
                            }
                        }
                        if root.error != "": Text {
                            text: root.error;
                            font-size: 12px;
                            font-weight: 600;
                            color: Theme.cutaway;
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
                            Text { text: "Leave setup?"; font-size: 13px; font-weight: 650; color: Theme.ink; }
                            Text { text: root.leave-note; font-size: 12px; color: Theme.ink2; wrap: word-wrap; }
                        }
                        VerticalLayout {
                            alignment: center;
                            Button { text: "Keep going"; clicked => { root.confirm-leave = false; } }
                        }
                        VerticalLayout {
                            alignment: center;
                            Button { text: "Leave"; danger: true; clicked => { root.leave(); } }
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
                    if root.can-back: Button { text: "Back"; clicked => { root.back(); } }
                    Rectangle { horizontal-stretch: 1; }
                    if root.can-skip: Button { text: "Skip, I'll add it in Settings"; clicked => { root.skip-key(); } }
                    Button { text: root.primary-text; primary: true; clicked => { root.next(); } }
                }
            }
        }
    }

    // Drive mode's consent: what it does, how to stop it. Allow stores it.
    export component DriveConsent inherits Window {
        title: "SkyNet Drive mode";
        width: 480px;
        background: Theme.surface;
        default-font-family: Theme.font;
        always-on-top: true;
        in property <string> heading;
        in property <[string]> points;
        callback allow();
        callback cancel();
        VerticalLayout {
            padding: 24px;
            spacing: 14px;
            HorizontalLayout {
                spacing: 10px;
                Logo { }
                Text {
                    text: root.heading;
                    font-size: 18px;
                    font-weight: 700;
                    color: Theme.ink;
                    vertical-alignment: center;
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

    // ---- History, Memory and per-app notes (windows-history) ----

    export struct HistoryRow { id: string, title: string, when: string, state: string, took: string }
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

    // History: past tasks newest first, a page at a time, and one task's actions.
    export component HistoryWindow inherits Window {
        title: "SkyNet History";
        preferred-width: 780px;
        preferred-height: 520px;
        min-width: 640px;
        min-height: 400px;
        background: Theme.surface;
        default-font-family: Theme.font;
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
        HorizontalLayout {
            Rectangle {
                width: 280px;
                background: Theme.sunken;
                VerticalLayout {
                    padding: 12px;
                    spacing: 8px;
                    Field {
                        text <=> root.query;
                        placeholder: "Search tasks";
                        changed text => { root.search(self.text); }
                    }
                    Flickable {
                        vertical-stretch: 1;
                        VerticalLayout {
                            alignment: start;
                            spacing: 2px;
                            for r in root.rows: Rectangle {
                                height: 48px;
                                border-radius: 8px;
                                background: r.id == root.selected ? Theme.canopy-soft : row-ta.has-hover ? Theme.hover : transparent;
                                row-ta := TouchArea {
                                    mouse-cursor: pointer;
                                    clicked => { root.select(r.id); }
                                }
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
                                            color: Theme.ink;
                                            overflow: elide;
                                        }
                                        Text {
                                            text: r.when;
                                            font-size: 11px;
                                            color: Theme.ink3;
                                        }
                                    }
                                    Text {
                                        text: r.took;
                                        font-family: "Cascadia Mono";
                                        font-size: 11px;
                                        color: Theme.ink3;
                                        vertical-alignment: center;
                                    }
                                }
                            }
                        }
                    }
                    HorizontalLayout {
                        spacing: 6px;
                        if root.has-newer: Button { text: "Newer"; height: 28px; clicked => { root.page(-1); } }
                        Text {
                            text: root.page-label;
                            font-size: 11px;
                            color: Theme.ink3;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                            horizontal-stretch: 1;
                        }
                        if root.has-older: Button { text: "Older"; height: 28px; clicked => { root.page(1); } }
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
                Text {
                    text: root.detail-meta;
                    font-size: 12px;
                    color: Theme.ink2;
                    wrap: word-wrap;
                }
                if root.detail-notes != "": Card {
                    min-height: notes-text.preferred-height + 20px;
                    notes-text := Text {
                        x: 10px;
                        width: parent.width - 20px;
                        text: root.detail-notes;
                        font-size: 12px;
                        color: Theme.ink2;
                        wrap: word-wrap;
                        vertical-alignment: center;
                    }
                }
                SectionTitle { text: root.steps.length == 0 ? "NO ACTIONS" : "ACTIONS"; }
                Flickable {
                    vertical-stretch: 1;
                    VerticalLayout {
                        alignment: start;
                        for s in root.steps: HorizontalLayout {
                            spacing: 10px;
                            padding-top: 6px;
                            padding-bottom: 6px;
                            Text {
                                text: s.n;
                                width: 24px;
                                font-family: "Cascadia Mono";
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
                                    font-family: "Cascadia Mono";
                                    font-size: 11px;
                                    color: Theme.ink3;
                                    overflow: elide;
                                }
                            }
                            Text {
                                text: s.ok ? "✓" : "✕";
                                font-size: 13px;
                                font-weight: 700;
                                color: s.ok ? Theme.landed : Theme.cutaway;
                                vertical-alignment: center;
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
                        clicked => { root.replay(root.selected); }
                    }
                    Button {
                        text: "Copy log";
                        clicked => { root.copy-log(root.selected); }
                    }
                }
                if root.action-status != "": Text {
                    text: root.action-status;
                    font-size: 12px;
                    color: Theme.ink2;
                    wrap: word-wrap;
                }
            }
        }
    }

    // Memory (what is remembered, Clear) and the notes for one app.
    export component MemoryWindow inherits Window {
        title: "SkyNet Memory and Notes";
        preferred-width: 560px;
        preferred-height: 640px;
        min-width: 480px;
        min-height: 420px;
        background: Theme.surface;
        default-font-family: Theme.font;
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
        callback add-note(int, string);
        callback save-edit(int, int, string);
        callback remove-app(int);
        callback refresh();
        Flickable {
            VerticalLayout {
                padding: 20px;
                spacing: 12px;
                alignment: start;
                HorizontalLayout {
                    spacing: 10px;
                    Logo { }
                    Text { text: "Memory and notes"; font-size: 18px; font-weight: 700; color: Theme.ink; vertical-alignment: center; }
                }
                SectionTitle { text: "MEMORY"; }
                Card {
                    VerticalLayout {
                        padding: 12px;
                        spacing: 6px;
                        Text {
                            text: root.memory-on
                                ? "Kept only on this PC, in your local app data. A short summary of your recent tasks and stated preferences goes to the model you picked with each request, so it plans with your context. Turn Memory off in Settings."
                                : "Memory is off (Settings): nothing new is remembered and nothing is sent.";
                            font-size: 12px;
                            color: Theme.ink2;
                            wrap: word-wrap;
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
                            color: Theme.cutaway;
                            wrap: word-wrap;
                        }
                        if !root.confirm-clear: HorizontalLayout {
                            alignment: end;
                            Button {
                                text: "Clear memory";
                                danger: true;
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
                            Button { text: "Cancel"; clicked => { root.confirm-clear = false; } }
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
                SectionTitle { text: "NOTES FOR ONE APP"; }
                Card {
                    VerticalLayout {
                        padding: 12px;
                        spacing: 8px;
                        Text {
                            text: "Instructions the model follows in one app only, such as how to sign emails in Outlook. An app's notes are sent only while SkyNet works in that app (Background), never for other apps. They never turn confirmations off.";
                            font-size: 12px;
                            color: Theme.ink2;
                            wrap: word-wrap;
                        }
                        if !root.notes-enabled: Text {
                            text: "Notes are off in the brain's config (app_notes = false), so none are sent.";
                            font-size: 12px;
                            color: Theme.hold;
                            wrap: word-wrap;
                        }
                        for app[i] in root.note-apps: VerticalLayout {
                            spacing: 4px;
                            HorizontalLayout {
                                spacing: 8px;
                                Text {
                                    text: app.label;
                                    font-size: 13px;
                                    font-weight: 650;
                                    color: Theme.ink;
                                    vertical-alignment: center;
                                    horizontal-stretch: 1;
                                    overflow: elide;
                                }
                                if root.confirm-remove != i: Button {
                                    text: "Remove";
                                    danger: true;
                                    height: 28px;
                                    clicked => { root.confirm-remove = i; }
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
                                    text: "Remove all notes";
                                    danger: true;
                                    height: 28px;
                                    clicked => {
                                        root.confirm-remove = -1;
                                        root.remove-app(i);
                                    }
                                }
                            }
                            for line[j] in app.lines: HorizontalLayout {
                                spacing: 8px;
                                padding-left: 10px;
                                Text {
                                    text: "• " + line;
                                    font-size: 12px;
                                    color: root.edit-app == i && root.edit-line == j ? Theme.canopy : Theme.ink2;
                                    wrap: word-wrap;
                                    vertical-alignment: center;
                                    horizontal-stretch: 1;
                                }
                                Button {
                                    text: "Edit";
                                    height: 26px;
                                    clicked => {
                                        root.edit-app = i;
                                        root.edit-line = j;
                                        root.note-text = line;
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
                                color: Theme.ink2;
                                vertical-alignment: center;
                                horizontal-stretch: 1;
                            }
                            Button { text: "Refresh"; height: 26px; clicked => { root.refresh(); } }
                        }
                        if root.edit-app < 0: Rectangle {
                            height: 120px;
                            border-radius: 8px;
                            background: Theme.sunken;
                            Flickable {
                                VerticalLayout {
                                    alignment: start;
                                    padding: 4px;
                                    if root.choices.length == 0: Text {
                                        text: "No apps with a window found. Open the app, then Refresh.";
                                        font-size: 12px;
                                        color: Theme.ink3;
                                        wrap: word-wrap;
                                    }
                                    for c[k] in root.choices: Rectangle {
                                        height: 28px;
                                        border-radius: 6px;
                                        background: k == root.choice ? Theme.canopy-soft : pick-ta.has-hover ? Theme.hover : transparent;
                                        pick-ta := TouchArea {
                                            mouse-cursor: pointer;
                                            clicked => { root.choice = k; }
                                        }
                                        Text {
                                            x: 8px;
                                            width: parent.width - 16px;
                                            text: c;
                                            font-size: 13px;
                                            font-weight: k == root.choice ? 650 : 400;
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
                            Field {
                                horizontal-stretch: 1;
                                text <=> root.note-text;
                                placeholder: root.edit-app >= 0 ? "Change the note" : "A note for the app you picked";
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
                                clicked => {
                                    if (root.working) {
                                    } else if (root.edit-app >= 0) {
                                        root.save-edit(root.edit-app, root.edit-line, root.note-text);
                                    } else {
                                        root.add-note(root.choice, root.note-text);
                                    }
                                }
                            }
                        }
                        if root.notes-status != "": Text {
                            text: root.notes-status;
                            font-size: 12px;
                            color: Theme.cutaway;
                            wrap: word-wrap;
                        }
                    }
                }
            }
        }
    }
}
