slint::slint! {
    #[edition = "1.19"]
    import { AboutSlint, Button, LineEdit, Palette } from "std-widgets.slint";

    // Geometry and colors of the document rows, for the native text surface.
    export struct Surface {
        scale: float, top: length, width: length, rows: int, cover: length,
        cell: length, control: length, visible: bool,
        ink: brush, paper: brush, gutter: brush, select: brush, mark: brush,
    }
    // What Slint draws around a row when the native surface is not in use.
    export struct Decor {
        row: int, changed: bool, from: int, to: int, caret: int, line: int, line-end: int,
    }
    export struct Run { column: int, wide: bool, control: bool, content: string }
    component Rail inherits Rectangle {
        in property <bool> across;
        in property <float> fraction;
        callback seek(float);
        property <length> travel: max(1px,(root.across ? self.width : self.height) - 42px);
        background: Palette.alternate-background;
        Rectangle {
            x: root.across ? root.fraction * root.travel : 3px;
            y: root.across ? 3px : root.fraction * root.travel;
            width: root.across ? 42px : 11px;
            height: root.across ? 11px : 42px;
            border-radius: 5px;
            background: drag.pressed ? #138b82 : drag.has-hover ? #38817d : #788997;
        }
        drag := TouchArea {
            property <length> pos: root.across ? self.mouse-x : self.mouse-y;
            property <length> grip;
            pointer-event(e) => {
                if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left) {
                    let d = self.pos - root.fraction * root.travel;
                    self.grip = d >= 0px && d <= 42px ? d : 21px;
                    root.seek(clamp((self.pos - self.grip) / root.travel, 0, 1));
                }
            }
            moved => {
                if self.pressed { root.seek(clamp((self.pos - self.grip) / root.travel, 0, 1)); }
            }
        }
    }

    export component Pad inherits Window {
        title: root.label == "" ? "Stratapad" : (root.dirty ? "● " : "") + root.label + "  —  Stratapad";
        background: Palette.background;
        preferred-width: 920px;
        preferred-height: 560px;
        min-width: 650px;
        min-height: 336px;
        in property <string> mono;
        in property <string> cjk;
        in property <int> first;
        in property <bool> measuring;
        in property <string> label;
        in property <string> status;
        in property <string> progress;
        in property <string> position;
        in-out property <string> read-error;
        in property <[string]> lines;
        in property <[string]> numbers;
        in property <bool> horizontal;
        in property <float> across;
        in property <bool> indexing;
        in property <bool> paused;
        in property <bool> log;
        in property <bool> following;
        in property <bool> mac;
        in-out property <bool> about;
        // The text can be edited now, so the keyboard belongs to the input field.
        in property <bool> editable;
        // The caret can be placed, for selecting even while the text is read-only.
        in property <bool> ready;
        in-out property <bool> dirty;
        // The file on disk is not the one that was read or saved.
        in-out property <bool> conflict;
        in property <bool> saving;
        in property <[Decor]> decor;
        private property <[Decor]> no-decor;
        // An open question, with one button for each choice.
        in property <string> question;
        in property <[string]> choices;
        in-out property <int> choice;
        private property <bool> asking: root.choices.length > 0;
        changed asking => { root.focus-document(); }
        changed about => { root.focus-document(); }
        changed editable => { if (nav.has-focus || proxy.has-focus) { root.focus-document(); } }
        callback answer(int);
        callback save();
        callback save-as();
        callback stop-saving();
        callback allow(bool);
        callback run(string);
        callback edge(bool);
        callback typed(string);
        callback key(string, KeyboardModifiers) -> bool;
        callback point(int, int, bool);
        callback word(int, int);
        callback save-done(int, string, bool);
        private property <bool> opened: root.label != "";
        private property <length> line-height-px: 24px;
        private property <length> cell: max(1px, measure.preferred-width / 10);
        forward-focus: nav;
        // Where the caret is on the page, for the input method's window.
        in property <int> caret-column;
        in property <int> caret-row;
        out property <int> rows: max(1, floor((view.height - 18px) / root.line-height-px));
        out property <int> cols: max(1, floor((view.width - 118px) / root.cell));
        in property <float> fraction;
        // True while the native surface shows the rows. Slint draws them otherwise.
        in property <bool> painted;
        out property <Surface> surface: {
            scale: 1px / 1phx, top: view.absolute-position.y, width: view.width - 17px,
            rows: root.rows, cover: root.read-error == "" ? 0px : 62px,
            cell: root.cell, control: root.control-size,
            visible: root.opened && !root.about && !root.asking,
            ink: Palette.foreground, paper: Palette.background, gutter: Palette.alternate-background,
            select: #1a9c8f60, mark: #d98a00,
        };
        callback restyle();
        changed surface => { root.restyle(); }
        private property <[string]> no-lines;
        private property <length> control-size: 16px * (measure.preferred-width / max(1px, control-measure.preferred-width));
        callback seek(float);
        callback scroll(int);
        callback pan(int);
        callback seek-across(float);
        callback benchmark-step(int);
        callback close-window();
        callback open-file();
        callback reload(string);
        callback jump(string) -> bool;
        callback follow();
        callback pause();
        pure callback runs(string) -> [Run];
        // Whatever covers the document gets the keys, so that none reach the text.
        public function focus-document() {
            if (root.asking) { answers.focus(); }
            else if (root.about) { credits.focus(); }
            else if (root.editable) { proxy.focus(); }
            else { nav.focus(); }
        }
        changed rows => { root.scroll(0); }
        changed cols => { root.scroll(0); }
        in property <bool> ime-control;
        // Line numbers are plain digits, which an input method would turn into phonetic symbols.
        out property <bool> digits: entry.has-focus;
        out property <bool> writing: proxy.has-focus;
        private property <bool> free: !root.composing && !root.asking && !root.about;
        // These shortcuts belong to the line number field while it is in use.
        private property <bool> text-keys: root.ready && root.free && !root.digits;
        callback bypass-ime();
        changed digits => { if (root.digits) { root.bypass-ime(); } }
        out property <bool> composing: proxy.preedit-text != "" || root.ime-control;
        MenuBar {
            Menu {
                title: "檔案";
                MenuItem { enabled: root.free; title: "開啟檔案…"; shortcut: @keys(Control + O); activated => { root.open-file(); } }
                MenuItem { enabled: root.opened && root.free; title: "儲存"; shortcut: @keys(Control + S); activated => { root.save(); } }
                MenuItem { enabled: root.ready && root.free; title: "另存新檔…"; shortcut: @keys(Control + Shift + S); activated => { root.save-as(); } }
                MenuItem { enabled: root.opened && root.free; title: "重新載入"; activated => { root.reload(""); } }
                MenuItem { enabled: root.free; title: "關閉視窗"; shortcut: @keys(Control + W); activated => { root.close-window(); } }
                // The system's own item would quit without asking about unsaved changes.
                if root.mac: MenuItem { role: quit; title: "結束 Stratapad"; activated => { root.close-window(); } }
            }
            Menu {
                title: "編輯";
                MenuItem { enabled: root.text-keys && root.editable; title: "復原"; shortcut: @keys(Control + Z); activated => { root.run("undo"); } }
                if !root.mac: MenuItem { enabled: root.text-keys && root.editable; title: "重做"; shortcut: @keys(Control + Y); activated => { root.run("redo"); } }
                if root.mac: MenuItem { enabled: root.text-keys && root.editable; title: "重做"; shortcut: @keys(Control + Shift + Z); activated => { root.run("redo"); } }
                MenuSeparator { }
                MenuItem { enabled: root.text-keys && root.editable; title: "剪下"; shortcut: @keys(Control + X); activated => { root.run("cut"); } }
                MenuItem { enabled: root.text-keys; title: "複製"; shortcut: @keys(Control + C); activated => { root.run("copy"); } }
                MenuItem { enabled: root.text-keys && root.editable; title: "貼上"; shortcut: @keys(Control + V); activated => { root.run("paste"); } }
                MenuItem { enabled: root.text-keys; title: "全選"; shortcut: @keys(Control + A); activated => { root.run("all"); } }
                MenuSeparator { }
                MenuItem { enabled: root.ready && root.free; title: root.editable ? "改為唯讀" : "允許編輯"; activated => { root.allow(!root.editable); } }
            }
            Menu {
                title: "檢視";
                MenuItem { enabled: root.opened && root.free; title: "跳至行號…"; shortcut: @keys(Control + G); activated => { entry.focus(); } }
                MenuItem { enabled: root.opened && root.free; title: "文件開頭"; shortcut: @keys(Control + Home); activated => { root.edge(false); } }
                MenuItem { enabled: root.opened && root.free; title: "文件結尾"; shortcut: @keys(Control + End); activated => { root.edge(true); } }
                MenuItem { enabled: root.log && root.free; title: root.following ? "停止跟隨" : "跟隨檔尾"; activated => { root.follow(); } }
                Menu { title: "佈景主題";
                    MenuItem { title: "跟隨系統"; activated => { Palette.color-scheme = ColorScheme.unknown; } }
                    MenuItem { title: "淺色"; activated => { Palette.color-scheme = ColorScheme.light; } }
                    MenuItem { title: "深色"; activated => { Palette.color-scheme = ColorScheme.dark; } }
                }
            }
            Menu {
                title: "以其他編碼重新開啟";
                MenuItem { enabled: root.opened && root.free; title: "自動偵測"; activated => { root.reload("auto"); } }
                MenuItem { enabled: root.opened && root.free; title: "UTF-8"; activated => { root.reload("UTF-8"); } }
                MenuItem { enabled: root.opened && root.free; title: "UTF-16LE"; activated => { root.reload("UTF-16LE"); } }
                MenuItem { enabled: root.opened && root.free; title: "UTF-16BE"; activated => { root.reload("UTF-16BE"); } }
                MenuItem { enabled: root.opened && root.free; title: "Big5"; activated => { root.reload("Big5"); } }
                MenuItem { enabled: root.opened && root.free; title: "GB18030"; activated => { root.reload("GB18030"); } }
                MenuItem { enabled: root.opened && root.free; title: "Shift_JIS"; activated => { root.reload("Shift_JIS"); } }
                MenuItem { enabled: root.opened && root.free; title: "windows-1252"; activated => { root.reload("windows-1252"); } }
            }
            Menu {
                title: "說明";
                MenuItem { enabled: root.free; title: "關於 Stratapad"; activated => { root.about = true; } }
            }
        }
        measure := Text { text: "0000000000"; font-family: root.mono; font-size: 16px; visible: false; }
        control-measure := Text {
            text: "␀␀␀␀␀␀␀␀␀␀"; visible: false;
            font-family: root.mac ? root.mono : "Segoe UI Symbol"; font-size: 16px;
        }
        VerticalLayout {
            spacing: 0px;
            Rectangle {
                height: 50px;
                cache-rendering-hint: true;
                background: Palette.alternate-background;
                HorizontalLayout {
                    padding: 9px; spacing: 8px;
                    Button { text: "開啟檔案"; clicked => { root.open-file(); } }
                    if root.opened : Button { text: root.saving ? "儲存中…" : "儲存"; enabled: (root.dirty || root.conflict) && !root.saving; clicked => { root.save(); root.focus-document(); } }
                    Text { text: root.opened ? (root.dirty ? "● " : "") + root.label : "Stratapad"; overflow: elide; min-width: 0px; font-weight: 600; vertical-alignment: center; horizontal-stretch: 1; }
                    if root.log : Button { text: root.following ? "停止跟隨" : "跟隨檔尾"; clicked => { root.follow(); } }
                    entry := LineEdit {
                        enabled: root.opened; width: 112px;
                        input-type: number; placeholder-text: "輸入行號";
                        accepted => { if root.jump(self.text) { self.text = ""; root.focus-document(); } }
                    }
                    Button { text: "跳行"; enabled: entry.enabled; clicked => {
                        if (entry.text == "") { entry.focus(); }
                        else if root.jump(entry.text) { entry.text = ""; root.focus-document(); }
                    } }
                }
                // A click must not take the focus from text that is being composed. Turning the
                // buttons off instead would make them blink with every character.
                if root.composing: TouchArea { }
            }
            view := Rectangle {
                vertical-stretch: 1; clip: true;
                if root.opened: Rectangle { x: 0px; width: 84px; background: Palette.alternate-background; }
                for line[index] in root.painted && root.surface.visible ? root.no-lines : root.lines: Rectangle {
                    y: Math.mod(index + root.lines.length - root.first, max(1,root.lines.length)) * root.line-height-px;
                    height: root.line-height-px;
                    Text {
                        x: 0px; width: 74px; font-family: root.mono; font-size: 14px;
                        horizontal-alignment: right; vertical-alignment: center;
                        color: Palette.foreground; opacity: 0.7;
                        text: root.numbers[index];
                    }
                    for run in root.runs(line): Text {
                        x: 96px + root.cell * run.column;
                        font-family: run.control ? control-measure.font-family : run.wide ? root.cjk : root.mono;
                        font-size: run.control ? root.control-size
                                   : run.wide ? 2 * root.cell : 16px;
                        horizontal-alignment: left;
                        vertical-alignment: center; color: Palette.foreground; text: run.content;
                    }
                }
                for d in root.painted && root.surface.visible ? root.no-decor : root.decor: Rectangle {
                    y: d.row * root.line-height-px; height: root.line-height-px;
                    if d.changed: Rectangle { x: 79px; width: 4px; background: root.surface.mark; }
                    if d.to > d.from: Rectangle {
                        x: 96px + root.cell * d.from; width: root.cell * (d.to - d.from); background: root.surface.select;
                    }
                    if d.line-end > d.line: Rectangle {
                        x: 96px + root.cell * d.line; width: root.cell * (d.line-end - d.line);
                        y: parent.height - 3px; height: 1.5px; background: Palette.foreground;
                    }
                    if d.caret >= 0: Rectangle {
                        x: 96px + root.cell * d.caret; width: 2px; y: 2px; height: parent.height - 4px; background: Palette.foreground;
                    }
                }
                nav := FocusScope {
                    key-pressed(ev) => { root.key(ev.text, ev.modifiers) ? accept : reject }
                }
                // Invisible. It receives typed text and tells the input method where the caret is.
                proxy := TextInput {
                    x: clamp(96px + root.cell * root.caret-column, 0px, max(0px, view.width - 140px));
                    y: clamp(root.line-height-px * root.caret-row, 0px, max(0px, view.height - root.line-height-px));
                    width: view.width - self.x - 17px; height: root.line-height-px;
                    enabled: root.editable;
                    opacity: 0;
                    font-size: 16px; font-family: root.mono;
                    single-line: true;
                    horizontal-alignment: left;
                    vertical-alignment: center;
                    key-pressed(ev) => { root.key(ev.text, ev.modifiers) ? accept : reject }
                    edited => {
                        let text = self.text;
                        self.text = "";
                        root.typed(text);
                    }
                }
                touch := TouchArea {
                    enabled: !root.measuring && !root.asking;
                    mouse-cursor: root.ready && self.mouse-x > 84px ? text : default;
                    property <int> at-row: clamp(floor(self.mouse-y / root.line-height-px), -3, root.rows + 2);
                    property <int> at-column: round((self.mouse-x - 96px) / root.cell);
                    pointer-event(e) => {
                        if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left && root.opened && !root.composing) {
                            root.focus-document();
                            root.point(self.at-row, self.at-column, e.modifiers.shift);
                        }
                    }
                    double-clicked => {
                        if (root.opened && !root.composing) { root.word(self.at-row, floor((self.mouse-x - 96px) / root.cell)); }
                    }
                    changed at-row => { if (self.pressed && !root.composing) { root.point(self.at-row, self.at-column, true); } }
                    changed at-column => { if (self.pressed && !root.composing) { root.point(self.at-row, self.at-column, true); } }
                    // A wheel notch arrives as 60px. Touchpads send fractions of it and
                    // a fast wheel sends several at once, so keep what is left over.
                    property <length> turned-x;
                    property <length> turned-y;
                    scroll-event(event) => {
                        if (event.delta-y == 0px && (!root.horizontal || event.delta-x == 0px)) { return reject; }
                        if (root.horizontal && event.delta-x != 0px) {
                            self.turned-x += event.delta-x;
                            let cells = round(self.turned-x / 3.75px);
                            self.turned-x -= cells * 3.75px;
                            if (cells != 0) { root.pan(-cells); }
                        } else {
                            self.turned-y += event.delta-y;
                            let lines = round(self.turned-y / 20px);
                            self.turned-y -= lines * 20px;
                            if (lines != 0) { root.scroll(-lines); }
                        }
                        accept
                    }
                }
                // Keep selecting while the pointer is held outside the page.
                Timer {
                    interval: 50ms;
                    running: touch.pressed && root.ready && !root.composing
                        && (touch.at-row < 0 || touch.at-row >= root.rows || touch.mouse-x < 84px || touch.mouse-x > view.width - 17px);
                    triggered => { root.point(touch.at-row, touch.at-column, true); }
                }
                if !root.opened && root.read-error == "": VerticalLayout {
                    alignment: center; spacing: 12px;
                    Text { font-size: 26px; font-weight: 600; horizontal-alignment: center; text: "Stratapad"; }
                    Text { horizontal-alignment: center; text: "把文字檔拖到這裡，或選取檔案開始閱讀"; }
                    HorizontalLayout {
                        alignment: center;
                        Button { primary: true; text: root.mac ? "開啟檔案   ⌘O" : "開啟檔案   Ctrl+O"; clicked => { root.open-file(); } }
                    }
                }
                if root.opened: Rail {
                    x: parent.width - self.width; y: 0px; width: 17px; height: parent.height - 17px;
                    fraction: root.fraction; seek(f) => { root.seek(f); }
                }
                if root.horizontal: Rail {
                    x: 0px; width: parent.width - 17px; height: 17px;
                    y: parent.height - self.height; across: true;
                    fraction: root.across; seek(f) => { root.seek-across(f); }
                }
                if root.read-error != "": Rectangle {
                    y: 0px; height: 62px; background: Palette.background;
                    // Tinting the theme keeps the text and buttons readable in both.
                    Rectangle { background: #ff8c1a33; }
                    HorizontalLayout {
                        padding: 10px; spacing: 8px;
                        Text { text: root.read-error; wrap: word-wrap; vertical-alignment: center; horizontal-stretch: 1; }
                        Button { text: "重新載入"; clicked => { root.reload(""); } }
                        Button { text: "關閉提示"; clicked => { root.read-error = ""; root.focus-document(); } }
                    }
                }
            }
            Rectangle {
                height: 38px; background: Palette.alternate-background;
                HorizontalLayout {
                    padding-left: 12px; padding-right: 12px; padding-top: 3px; padding-bottom: 3px; spacing: 12px;
                    Text { vertical-alignment: center; font-size: 13px; overflow: elide; min-width: 0px;
                        text: root.status;
                        horizontal-stretch: 1; }
                    Text { vertical-alignment: center; font-size: 13px; text: root.progress; }
                    if root.saving: Button { text: "停止儲存"; clicked => { root.stop-saving(); root.focus-document(); } }
                    if root.indexing || root.paused: Button { text: root.paused ? "重建索引" : "取消"; clicked => { root.pause(); root.focus-document(); } }
                    Text { vertical-alignment: center; font-size: 13px; font-weight: 600; text: root.position; }
                }
            }
        }
        credits := FocusScope {
            visible: root.about;
            enabled: root.about;
            key-pressed(ev) => {
                if (ev.text == Key.Escape || ev.text == Key.Return || ev.text == Key.Space) { root.about = false; }
                accept
            }
            if root.about: Rectangle {
                background: Palette.background;
                TouchArea { }
                VerticalLayout {
                    alignment: center; spacing: 12px;
                    Text { text: "Stratapad   ·   M3"; horizontal-alignment: center; font-size: 22px; }
                    AboutSlint { height: 112px; }
                    HorizontalLayout {
                        alignment: center;
                        Button { text: "關閉"; clicked => { root.about = false; } }
                    }
                }
            }
        }
        answers := FocusScope {
            visible: root.asking;
            enabled: root.asking;
            key-pressed(ev) => {
                let last = root.choices.length - 1;
                if (ev.text == Key.Escape) { root.answer(last); return accept; }
                if (ev.text == Key.Return || ev.text == Key.Space) { root.answer(root.choice); return accept; }
                if (ev.text == Key.RightArrow || ev.text == Key.Tab) { root.choice = root.choice >= last ? 0 : root.choice + 1; }
                if (ev.text == Key.LeftArrow || ev.text == Key.Backtab) { root.choice = root.choice <= 0 ? last : root.choice - 1; }
                accept
            }
            Rectangle { background: #00000066; TouchArea { } }
            Rectangle {
                x: (parent.width - self.width) / 2; y: (parent.height - self.height) / 2;
                width: min(520px, parent.width - 40px); height: question.preferred-height;
                background: Palette.background; border-radius: 8px;
                border-width: 1px; border-color: Palette.border;
                question := VerticalLayout {
                    padding: 24px; spacing: 20px;
                    Text { text: root.question; wrap: word-wrap; font-size: 15px; }
                    HorizontalLayout {
                        alignment: end; spacing: 8px;
                        for label[i] in root.choices: Button {
                            text: label; primary: i == root.choice; clicked => { root.answer(i); }
                        }
                    }
                }
            }
        }
    }
}
