slint::slint! {
    #[edition = "1.19"]
    import { AboutSlint, Button, Palette } from "std-widgets.slint";

    export component Pad inherits Window {
        title: "Stratapad";
        background: #ffffff;
        preferred-width: 1120px;
        preferred-height: 740px;
        min-width: 660px;
        min-height: 340px;

        in property <string> mono;
        in property <int> first;
        in property <bool> measuring;
        in property <string> label: "載入中…";
        in property <string> status;
        in property <string> read-error;
        in property <[string]> lines;
        in property <bool> horizontal;
        in-out property <bool> about;
        in-out property <bool> typing;
        private property <length> line-height-px: 26px;
        private property <length> cell: max(1px, measure.preferred-width / 10);
        forward-focus: nav;
        private property <length> cx: 20px;
        private property <length> cy: 0px;
        out property <int> rows: max(1, floor(view.height / root.line-height-px));
        out property <int> cols: max(1, floor((view.width - 38px) / root.cell));
        in property <float> fraction;
        callback seek(float);
        callback scroll(int);
        callback benchmark-step(int);
        callback reset-view();
        callback close-window();
        callback picked(int);
        pure callback count-cells(string) -> int;
        pure callback input-preview(string, int, string) -> {left: string, right: string};

        changed rows => { root.scroll(0); }
        changed cols => { root.scroll(0); }

        in property <bool> ime-control;
        out property <bool> composing: proxy.preedit-text != "" || root.ime-control;
        MenuBar {
            Menu {
                title: "檔案";
                MenuItem { enabled: !root.composing; title: "開啟測試檔"; shortcut: @keys(Control + O); activated => { root.picked(0); } }
                MenuItem { enabled: !root.composing; title: "關閉視窗"; shortcut: @keys(Control + W); activated => { root.close-window(); } }
            }
            Menu {
                title: "檢視";
                MenuItem { enabled: !root.composing; title: "回到開頭"; shortcut: @keys(Control + Home); activated => { root.reset-view(); } }
                MenuItem { enabled: !root.composing; title: "中英文混排"; activated => { root.picked(1); } }
                MenuItem { enabled: !root.composing; title: "超長行"; activated => { root.picked(2); } }
            }
            Menu {
                title: "說明";
                MenuItem { enabled: !root.composing; title: "關於 Stratapad"; activated => { root.about = true; } }
            }
        }

        measure := Text { text: "0000000000"; font-family: root.mono; font-size: 16px; visible: false; }
        VerticalLayout {
            spacing: 0px;
            Rectangle {
                height: 48px;
                cache-rendering-hint: true;
                background: Palette.background;
                HorizontalLayout {
                    padding-left: 16px; padding-right: 16px; spacing: 10px;
                    Text { text: root.label; font-weight: 600; color: Palette.foreground; vertical-alignment: center; horizontal-stretch: 1; }
                    for name[index] in ["大型 log", "混合字型", "超長行"] : Button {
                        enabled: !root.composing;
                        text: name;
                        clicked => { root.picked(index); }
                    }
                    Button { enabled: !root.composing; text: root.typing ? "結束輸入測試" : "測試中文輸入";
                        clicked => {
                            root.typing = !root.typing;
                            if (root.typing) { proxy.focus(); } else { nav.focus(); }
                        }
                    }
                }
            }

            view := Rectangle {
                vertical-stretch: 1;
                clip: true;
                for line[index] in root.lines: Text {
                    x: 20px; y: Math.mod(index + root.lines.length - root.first, max(1,root.lines.length)) * root.line-height-px; height: root.line-height-px;
                    font-family: root.mono; font-size: 16px;
                    vertical-alignment: center;
                    color: #253448;
                    text: line;
                }
                nav := FocusScope {
                    key-pressed(ev) => {
                        if root.measuring { return reject; }
                        if (ev.text == Key.PageDown) { root.scroll(root.rows - 2); return accept; }
                        if (ev.text == Key.PageUp) { root.scroll(2 - root.rows); return accept; }
                        if (ev.text == Key.DownArrow || ev.text == Key.RightArrow) { root.scroll(1); return accept; }
                        if (ev.text == Key.UpArrow || ev.text == Key.LeftArrow) { root.scroll(-1); return accept; }
                        reject
                    }
                }
                proxy := TextInput {
                    x: min(root.cx, view.width - 140px); y: min(root.cy, view.height - root.line-height-px);
                    width: view.width - self.x - (root.horizontal ? 0px : track.width); height: root.line-height-px;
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
                        if (root.composing) { return; }
                        nav.focus();
                        root.cx = max(20px, min(view.width - 140px, 20px + floor((self.mouse-x - 20px)/root.cell) * root.cell));
                        root.cy = min(view.height - root.line-height-px, floor(self.mouse-y / root.line-height-px) * root.line-height-px);
                        if (root.typing) { proxy.focus(); }
                    }
                    scroll-event(event) => {
                        if (event.delta-y == 0px && (!root.horizontal || event.delta-x == 0px)) { return reject; }
                        if (root.horizontal && event.delta-x != 0px) {
                            root.scroll(event.delta-x < 0px ? 16 : -16);
                        } else {
                            root.scroll(event.delta-y < 0px ? 3 : -3);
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
                // Keep errors outside the vertical layout. Changing the row
                // count here would cause another read of the failing viewport.
                if root.read-error != "": Text {
                    x: 14px;
                    y: root.typing && proxy.y < parent.height / 2 ? parent.height / 2 : 0px;
                    width: parent.width - 48px; height: parent.height / 2 - 20px;
                    text: root.read-error;
                    wrap: char-wrap;
                    vertical-alignment: center;
                    color: #9f281e;
                    font-size: 14px;
                }
                track := Rectangle {
                    x: root.horizontal ? 0px : parent.width - self.width;
                    y: root.horizontal ? parent.height - self.height : 0px;
                    width: root.horizontal ? parent.width : 18px;
                    height: root.horizontal ? 18px : parent.height;
                    background: #edf1f4;
                    property <length> travel: (root.horizontal ? self.width : self.height) - 42px;
                    thumb := Rectangle {
                        x: root.horizontal ? root.fraction * track.travel : 3px;
                        y: root.horizontal ? 3px : root.fraction * track.travel;
                        width: root.horizontal ? 42px : 12px;
                        height: root.horizontal ? 12px : 42px;
                        border-radius: 6px;
                        background: drag.pressed ? #09695f : drag.has-hover ? #37746d : #738798;
                    }
                    drag := TouchArea {
                        enabled: !root.measuring;
                        property <length> pos: root.horizontal ? self.mouse-x : self.mouse-y;
                        property <length> grip;
                        pointer-event(e) => {
                            if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left) {
                                let d = self.pos - root.fraction * track.travel;
                                self.grip = d >= 0px && d <= 42px ? d : 21px;
                                root.seek(clamp((self.pos - self.grip) / track.travel, 0, 1));
                            }
                        }
                        moved => {
                            if (self.pressed) {
                                root.seek(clamp((self.pos - self.grip) / track.travel, 0, 1));
                            }
                        }
                    }
                }
            }
            Rectangle {
                height: 34px; background: #f3f6f8;
                Text {
                    x: 14px; width: parent.width - 148px; vertical-alignment: center;
                    text: root.read-error != "" ? "讀取失敗  ·  請核對測試檔，從專案根目錄重新開啟" :
                          root.typing ? "輸入測試  ·  點選文字區移動輸入位置    |    已確定 " + root.count-cells(proxy.text) + " 欄    |    不寫回檔案" : root.status;
                    font-size: 13px; color: #125f59; overflow: elide;
                }
                Text {
                    x: parent.width - 130px; width: 115px;
                    vertical-alignment: center; horizontal-alignment: right;
                    text: "位置  " + round(root.fraction * 1000) / 10 + "%";
                    font-size: 14px; font-weight: 600; color: #09695f;
                }
            }
        }
        if root.about: Rectangle {
            background: Palette.background;
            VerticalLayout {
                alignment: center; spacing: 12px;
                Text { text: "Stratapad   ·   M0"; horizontal-alignment: center; font-size: 22px; }
                AboutSlint { height: 112px; }
                Button { text: "關閉"; clicked => { root.about = false; } }
            }
        }
    }
}
