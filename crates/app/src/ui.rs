slint::slint! {
    #[edition = "1.19"]
    import { AboutSlint, Button, LineEdit, Palette } from "std-widgets.slint";

    // Geometry and colors of the document rows, for the native text surface.
    export struct Surface {
        scale: float, top: length, width: length, rows: int, cover: length,
        cell: length, control: length, visible: bool,
        ink: brush, paper: brush, gutter: brush,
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
        title: root.label == "" ? "Stratapad" : root.label + "  —  Stratapad";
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
        in-out property <bool> typing;
        private property <bool> opened: root.label != "";
        private property <length> line-height-px: 24px;
        private property <length> cell: max(1px, measure.preferred-width / 10);
        forward-focus: nav;
        private property <length> cx: 96px;
        private property <length> cy: 0px;
        out property <int> rows: max(1, floor((view.height - 18px) / root.line-height-px));
        out property <int> cols: max(1, floor((view.width - 118px) / root.cell));
        in property <float> fraction;
        // True while the native surface shows the rows. Slint draws them otherwise.
        in property <bool> painted;
        out property <Surface> surface: {
            scale: 1px / 1phx, top: view.absolute-position.y, width: view.width - 17px,
            rows: root.rows, cover: root.read-error == "" ? 0px : 62px,
            cell: root.cell, control: root.control-size,
            visible: root.opened && !root.about && !root.typing,
            ink: Palette.foreground, paper: Palette.background, gutter: Palette.alternate-background,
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
        pure callback count-cells(string) -> int;
        pure callback input-preview(string, int, string) -> {left: string, right: string};
        public function focus-document() { nav.focus(); }
        changed rows => { root.scroll(0); }
        changed cols => { root.scroll(0); }
        in property <bool> ime-control;
        // Line numbers are plain digits, which an input method would turn into phonetic symbols.
        out property <bool> digits: entry.has-focus;
        callback bypass-ime();
        changed digits => { if (root.digits) { root.bypass-ime(); } }
        out property <bool> composing: proxy.preedit-text != "" || root.ime-control;
        MenuBar {
            Menu {
                title: "檔案";
                MenuItem { enabled: !root.composing; title: "開啟檔案…"; shortcut: @keys(Control + O); activated => { root.open-file(); } }
                MenuItem { enabled: root.opened && !root.composing; title: "重新載入"; activated => { root.reload(""); } }
                MenuItem { enabled: !root.composing; title: "關閉視窗"; shortcut: @keys(Control + W); activated => { root.close-window(); } }
            }
            Menu {
                title: "檢視";
                MenuItem { enabled: root.opened && !root.composing; title: "跳至行號…"; shortcut: @keys(Control + G); activated => { entry.focus(); } }
                MenuItem { enabled: root.opened && !root.composing; title: "文件開頭"; shortcut: @keys(Control + Home); activated => { root.seek(0); } }
                MenuItem { enabled: root.opened && !root.composing; title: "文件結尾"; shortcut: @keys(Control + End); activated => { root.seek(1); } }
                MenuItem { enabled: root.log && !root.composing; title: root.following ? "停止跟隨" : "跟隨檔尾"; activated => { root.follow(); } }
                Menu { title: "佈景主題";
                    MenuItem { title: "跟隨系統"; activated => { Palette.color-scheme = ColorScheme.unknown; } }
                    MenuItem { title: "淺色"; activated => { Palette.color-scheme = ColorScheme.light; } }
                    MenuItem { title: "深色"; activated => { Palette.color-scheme = ColorScheme.dark; } }
                }
            }
            Menu {
                title: "以其他編碼重新開啟";
                MenuItem { enabled: root.opened; title: "自動偵測"; activated => { root.reload("auto"); } }
                MenuItem { enabled: root.opened; title: "UTF-8"; activated => { root.reload("UTF-8"); } }
                MenuItem { enabled: root.opened; title: "UTF-16LE"; activated => { root.reload("UTF-16LE"); } }
                MenuItem { enabled: root.opened; title: "UTF-16BE"; activated => { root.reload("UTF-16BE"); } }
                MenuItem { enabled: root.opened; title: "Big5"; activated => { root.reload("Big5"); } }
                MenuItem { enabled: root.opened; title: "GB18030"; activated => { root.reload("GB18030"); } }
                MenuItem { enabled: root.opened; title: "Shift_JIS"; activated => { root.reload("Shift_JIS"); } }
                MenuItem { enabled: root.opened; title: "windows-1252"; activated => { root.reload("windows-1252"); } }
            }
            Menu {
                title: "說明";
                MenuItem { enabled: !root.composing; title: "中文輸入測試（不寫入檔案）"; activated => {
                    root.typing = !root.typing;
                    if root.typing { proxy.text = ""; proxy.focus(); } else { nav.focus(); }
                } }
                MenuItem { enabled: !root.composing; title: "關於 Stratapad"; activated => { root.about = true; } }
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
                    Button { text: "開啟檔案"; enabled: !root.composing; clicked => { root.open-file(); } }
                    Text { text: root.opened ? root.label : "Stratapad"; overflow: elide; min-width: 0px; font-weight: 600; vertical-alignment: center; horizontal-stretch: 1; }
                    if root.log : Button { text: root.following ? "停止跟隨" : "跟隨檔尾"; enabled: !root.composing; clicked => { root.follow(); } }
                    entry := LineEdit {
                        enabled: root.opened && !root.composing; width: 112px;
                        input-type: number; placeholder-text: "輸入行號";
                        accepted => { if root.jump(self.text) { self.text = ""; nav.focus(); } }
                    }
                    Button { text: "跳行"; enabled: entry.enabled; clicked => {
                        if (entry.text == "") { entry.focus(); }
                        else if root.jump(entry.text) { entry.text = ""; nav.focus(); }
                    } }
                    if root.typing : Button { text: "結束測試"; clicked => { root.typing = false; nav.focus(); } }
                }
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
                nav := FocusScope {
                    key-pressed(ev) => {
                        if root.measuring || root.composing || !root.opened { return reject; }
                        if ev.text == Key.PageDown { root.scroll(max(1,root.rows - 1)); return accept; }
                        if ev.text == Key.PageUp { root.scroll(min(-1,1 - root.rows)); return accept; }
                        if ev.text == Key.DownArrow || ev.text == Key.UpArrow {
                            if root.mac && ev.modifiers.control { root.seek(ev.text == Key.DownArrow ? 1 : 0); }
                            else { root.scroll(ev.text == Key.DownArrow ? 1 : -1); }
                            return accept;
                        }
                        if ev.text == Key.Home || ev.text == Key.End {
                            if ev.modifiers.control { root.seek(ev.text == Key.Home ? 0 : 1); }
                            else { root.seek-across(ev.text == Key.Home ? 0 : 1); }
                            return accept;
                        }
                        if ev.text == Key.RightArrow || ev.text == Key.LeftArrow {
                            if root.mac && ev.modifiers.control { root.seek-across(ev.text == Key.RightArrow ? 1 : 0); }
                            else { root.pan(ev.text == Key.RightArrow ? 4 : -4); }
                            return accept;
                        }
                        reject
                    }
                }
                proxy := TextInput {
                    x: min(root.cx, view.width - 140px); y: min(root.cy, view.height - root.line-height-px);
                    width: view.width - self.x - (17px); height: root.line-height-px;
                    enabled: root.typing;
                    opacity: 0;
                    font-size: 16px; font-family: root.mono;
                    single-line: true;
                    horizontal-alignment: left;
                    vertical-alignment: center;
                }
                TouchArea {
                    enabled: !root.measuring;
                    clicked => {
                        if (!root.opened || root.composing) { return; }
                        nav.focus();
                        root.cx = max(96px, min(view.width - 140px, 96px + floor((self.mouse-x - 96px)/root.cell) * root.cell));
                        root.cy = min(view.height - root.line-height-px, floor(self.mouse-y / root.line-height-px) * root.line-height-px);
                        if (root.typing) { proxy.focus(); }
                    }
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
                if root.typing: Rectangle {
                    x: proxy.x; y: proxy.y; width: proxy.width; height: proxy.height;
                    background: #d9f1eb;
                    clip: true;
                    private property <{left: string, right: string}> preview: root.input-preview(proxy.text, proxy.cursor-position-byte-offset, proxy.preedit-text);
                    prefix := Text {
                        x: min(0px, parent.width - self.preferred-width - 2px);
                        y: 0px; height: parent.height; horizontal-alignment: left;
                        font-family: root.mono; font-size: 16px; vertical-alignment: center;
                        color: #0c4c46; text: parent.preview.left;
                    }
                    Text {
                        x: prefix.x + prefix.preferred-width; y: 0px; height: parent.height;
                        font-family: root.mono; font-size: 16px; vertical-alignment: center;
                        color: #0c4c46; text: parent.preview.right;
                    }
                    Rectangle {
                        x: prefix.x + prefix.preferred-width;
                        width: 2px; background: #11685f;
                    }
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
                        Button { text: "關閉提示"; clicked => { root.read-error = ""; nav.focus(); } }
                    }
                }
            }
            Rectangle {
                height: 38px; background: Palette.alternate-background;
                HorizontalLayout {
                    padding-left: 12px; padding-right: 12px; padding-top: 3px; padding-bottom: 3px; spacing: 12px;
                    Text { vertical-alignment: center; font-size: 13px; overflow: elide; min-width: 0px;
                        text: root.typing ? "輸入測試   ·   已確定 " + root.count-cells(proxy.text) + " 欄   ·   不寫回檔案" : root.status;
                        horizontal-stretch: 1; }
                    Text { vertical-alignment: center; font-size: 13px; text: root.progress; }
                    if root.indexing || root.paused: Button { text: root.paused ? "重建索引" : "取消"; clicked => { root.pause(); nav.focus(); } }
                    Text { vertical-alignment: center; font-size: 13px; font-weight: 600; text: root.position; }
                }
            }
        }
        if root.about: Rectangle {
            background: Palette.background;
            TouchArea { }
            VerticalLayout {
                alignment: center; spacing: 12px;
                Text { text: "Stratapad   ·   M2"; horizontal-alignment: center; font-size: 22px; }
                AboutSlint { height: 112px; }
                HorizontalLayout {
                    alignment: center;
                    Button { text: "關閉"; clicked => { root.about = false; nav.focus(); } }
                }
            }
        }
    }
}
