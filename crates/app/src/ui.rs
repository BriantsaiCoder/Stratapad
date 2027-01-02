slint::slint! {
    #[edition = "1.19"]
    import { AboutSlint, Button, CheckBox, LineEdit, ListView, Palette, ScrollView } from "std-widgets.slint";

    // Geometry and colors of the document rows, for the native text surface.
    export struct Surface {
        scale: float, left: length, top: length, width: length, rows: int,
        cell: length, control: length, visible: bool,
        ink: brush, paper: brush, gutter: brush, select: brush, mark: brush,
        found: brush, teal: brush,
    }
    // What Slint draws around a row when the native surface is not in use.
    export struct Span { from: int, to: int }
    export struct Decor {
        row: int, changed: bool, marked: bool, select: Span, found: [Span], caret: int, line: Span,
    }
    export struct Run { column: int, wide: bool, control: bool, content: string }
    export struct Tab { id: int, name: string, tip: string, dirty: bool, saving: bool }
    export struct MarkRow { line: string, text: string }
    // A row in a list of matches: a line and where they are in it, a file (1) or a remark (2).
    export struct Hit { kind: int, line: string, content: string, spots: [Span] }
    export struct VersionRow { when: string, size: string }

    // What a button without words does, and the key for it.
    component Tip inherits Rectangle {
        in property <string> text;
        background: Palette.alternate-background;
        border-width: 1px; border-color: Palette.border; border-radius: 4px;
        HorizontalLayout { padding: 6px; padding-left: 8px; padding-right: 8px; Text { text: root.text; color: Palette.foreground; } }
    }

    // A text that may be longer than its place. Slint puts a tooltip 8 px below the
    // pointer and centers it there, even if that is not inside the window. It stays
    // while the pointer moves on.
    component Whole inherits Rectangle {
        in property <string> text;
        // Where the pointer is, and how far the window goes to the right and below.
        in property <length> pointer-x;
        in property <length> pointer-y;
        in property <length> wide;
        in property <length> high;
        private property <length> from-x;
        private property <length> from-y;
        init => { root.from-x = root.pointer-x; root.from-y = root.pointer-y; }
        x: clamp(self.width / -2, 12px - root.from-x, root.wide - 12px - root.from-x - self.width);
        y: min(0px, root.high - 8px - root.from-y - self.height);
        width: told.width + 16px;
        height: told.height + 12px;
        background: Palette.alternate-background;
        border-width: 1px; border-color: Palette.border; border-radius: 4px;
        told := Text {
            x: 8px; y: 6px; width: min(self.preferred-width, root.wide - 40px);
            text: root.text; color: Palette.foreground; wrap: char-wrap;
        }
    }

    component TabItem inherits Rectangle {
        in property <Tab> tab;
        in property <string> key;
        in property <bool> active;
        in property <bool> locked;
        out property <bool> hovered: touch.has-hover || cross.has-hover;
        callback choose();
        callback close();
        // How far the tab is dragged, and the end of it.
        callback drag(length);
        callback drop();
        width: 180px;
        clip: true;
        background: root.active ? Palette.background : root.hovered ? Palette.background.transparentize(50%) : transparent;
        accessible-role: AccessibleRole.tab;
        accessible-label: root.tab.name + (root.tab.dirty ? "，未儲存" : "") + (root.tab.saving ? "，儲存中" : "");
        accessible-description: root.tab.tip;
        accessible-item-selected: root.active;
        accessible-action-default => { root.choose(); }
        touch := TouchArea {
            enabled: !root.locked;
            property <bool> moving;
            pointer-event(e) => {
                if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left) { root.choose(); }
                if (e.kind == PointerEventKind.up && e.button == PointerEventButton.middle) { root.close(); }
                if (e.kind == PointerEventKind.up || e.kind == PointerEventKind.cancel) {
                    if (self.moving) { self.moving = false; root.drop(); }
                }
            }
            moved => {
                let far = self.mouse-x - self.pressed-x;
                if (self.pressed && (self.moving || abs(far) > 12px)) { self.moving = true; root.drag(far); }
            }
        }
        HorizontalLayout {
            padding-left: 12px; padding-right: 4px; spacing: 4px;
            Text {
                text: (root.tab.saving ? "↻ " : root.tab.dirty ? "● " : "") + root.tab.name;
                overflow: elide; vertical-alignment: center; horizontal-stretch: 1; min-width: 0px;
                font-weight: root.active ? 600 : 400;
            }
            Rectangle {
                width: 24px;
                accessible-role: button; accessible-label: "關閉分頁 " + root.tab.name;
                accessible-action-default => { root.close(); }
                Rectangle { width: 20px; height: 20px; border-radius: 4px; background: cross.has-hover ? #78899755 : transparent; }
                Text { text: "×"; font-size: 16px; horizontal-alignment: center; vertical-alignment: center; }
                cross := TouchArea { enabled: !root.locked; clicked => { root.close(); } }
                Tooltip { Tip { text: "關閉分頁（" + root.key + "）"; } }
            }
        }
        if root.active: Rectangle { y: parent.height - 2px; height: 2px; background: #1a9c8f; }
        Rectangle { x: parent.width - 1px; width: 1px; background: Palette.border; }
    }

    // One line of a list that the pointer or the panel's keys can pick.
    component Item inherits Rectangle {
        in property <string> lead;
        in property <string> content;
        in property <length> lead-width: 60px;
        in property <bool> picked;
        callback pick();
        callback use();
        height: 30px;
        clip: true;
        background: root.picked ? #1a9c8f40 : area.has-hover ? Palette.alternate-background : transparent;
        accessible-role: list-item;
        accessible-label: root.lead + " " + root.content;
        accessible-item-selected: root.picked;
        accessible-action-default => { root.pick(); root.use(); }
        area := TouchArea { clicked => { root.pick(); } double-clicked => { root.use(); } }
        HorizontalLayout {
            padding-left: 10px; padding-right: 10px; spacing: 10px;
            Text { width: root.lead-width; text: root.lead; vertical-alignment: center; font-weight: 600; overflow: elide; }
            Text { text: root.content; vertical-alignment: center; overflow: elide; horizontal-stretch: 1; min-width: 0px; }
        }
    }

    // A small button, also for a choice that stays on.
    component Chip inherits Rectangle {
        in property <string> text;
        in property <string> name;
        in property <string> key;
        in property <bool> on;
        in property <bool> toggles;
        in property <bool> enabled: true;
        callback clicked();
        height: 30px;
        width: max(30px, face.preferred-width + 14px);
        border-radius: 4px;
        border-width: keys.has-focus ? 2px : 1px;
        border-color: keys.has-focus ? Palette.foreground : root.on ? #1a9c8f : Palette.border;
        background: root.on ? #1a9c8f50 : area.has-hover && root.enabled ? #78899740 : transparent;
        accessible-role: button;
        accessible-label: root.name;
        accessible-checkable: root.toggles;
        accessible-checked: root.on;
        accessible-enabled: root.enabled;
        accessible-action-default => { root.clicked(); }
        face := Text { text: root.text; horizontal-alignment: center; vertical-alignment: center; opacity: root.enabled ? 1 : 0.4; }
        keys := FocusScope {
            enabled: root.enabled;
            focus-on-click: false;
            key-pressed(ev) => {
                if (ev.text == Key.Return || ev.text == Key.Space) { root.clicked(); return accept; }
                reject
            }
        }
        area := TouchArea { enabled: root.enabled; clicked => { root.clicked(); } }
        if root.name != root.text: Tooltip { Tip { text: root.key == "" ? root.name : root.name + "（" + root.key + "）"; } }
    }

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

    // The list of matches at the bottom, with the rows on screen only.
    component Results inherits FocusScope {
        in property <bool> open;
        in property <length> size;
        in property <[Hit]> hits;
        // The row of the first one of them, the one that belongs there, and how many fit.
        in property <int> start;
        in property <int> first;
        in property <int> shown;
        in property <int> total;
        in property <int> current;
        in property <string> note;
        // The folder they are in, if that is not plain.
        in property <string> place;
        in property <bool> busy;
        // An input method is at work, so nothing may take the focus from it.
        in property <bool> locked;
        in property <string> mono;
        in property <string> cjk;
        in property <string> control-font;
        in property <length> line-size;
        in property <length> cell;
        in property <length> control;
        in property <brush> mark;
        pure callback runs(string) -> [Run];
        callback scroll(int);
        // A key leads to a row, and a press on one uses it, too.
        callback go(int);
        callback use(int);
        callback enter();
        callback close();
        callback stop();
        callback export();
        callback resize(length);
        height: root.open ? root.size : 0px;
        visible: root.open;
        enabled: root.open;
        key-pressed(ev) => {
            if (ev.text == Key.Escape) { root.close(); return accept; }
            if (ev.text == Key.Return) { root.enter(); return accept; }
            if (ev.text == Key.DownArrow) { root.go(root.current + 1); return accept; }
            if (ev.text == Key.UpArrow) { root.go(root.current - 1); return accept; }
            if (ev.text == Key.PageDown) { root.go(max(root.current, 0) + root.shown); return accept; }
            if (ev.text == Key.PageUp) { root.go(root.current - root.shown); return accept; }
            if (ev.text == Key.Home) { root.go(0); return accept; }
            if (ev.text == Key.End) { root.go(root.total - 1); return accept; }
            reject
        }
        Rectangle { background: Palette.background; }
        HorizontalLayout {
            y: 2px; height: 34px; padding-left: 12px; padding-right: 8px; padding-top: 2px; padding-bottom: 2px; spacing: 6px;
            Text { text: "搜尋結果"; font-weight: 600; vertical-alignment: center; }
            // The end of a long path tells more than its beginning, and the note more than both.
            if root.place != "": source := Rectangle {
                width: min(path.preferred-width, max(120px, root.width - 300px - told.preferred-width));
                clip: true;
                path := Text { x: parent.width - self.width; width: self.preferred-width; height: parent.height; text: root.place; vertical-alignment: center; }
                if path.preferred-width > self.width: Rectangle {
                    x: 0px; width: 16px; background: Palette.background;
                    Text { x: 0px; text: "…"; vertical-alignment: center; }
                }
                near := TouchArea { }
                if root.open: Tooltip { Whole { text: root.place; pointer-x: source.x + near.mouse-x; pointer-y: source.y + near.mouse-y; wide: root.width; high: root.height; } }
            }
            told := Text { text: root.note; vertical-alignment: center; overflow: elide; min-width: 0px; horizontal-stretch: 1; }
            Chip { text: "匯出…"; name: "匯出搜尋結果"; enabled: root.total > 0; clicked => { root.export(); } }
            if root.busy: Chip { text: "停止"; name: "停止搜尋"; clicked => { root.stop(); } }
            Chip { text: "×"; name: "關閉搜尋結果"; clicked => { root.close(); } }
        }
        Rectangle {
            y: 38px; height: parent.height - 38px; clip: true;
            TouchArea {
                property <length> turned;
                scroll-event(event) => {
                    self.turned += event.delta-y;
                    let lines = round(self.turned / 20px);
                    self.turned -= lines * 20px;
                    if (lines != 0) { root.scroll(root.first - lines); }
                    accept
                }
            }
            for hit[i] in root.hits: row := Rectangle {
                y: i * root.line-size; height: root.line-size;
                // A file or a remark has no number and begins further to the left.
                property <length> left: hit.kind == 0 ? 96px : hit.kind == 1 ? 32px : 96px;
                property <[Run]> parts: root.runs(hit.content);
                property <Run> last: self.parts[self.parts.length - 1];
                property <length> end: self.left + root.cell * (self.last.column + self.last.content.character-count * (self.last.wide ? 2 : 1));
                background: root.start + i == root.current ? #1a9c8f40 : over.has-hover || hit.kind == 1 ? Palette.alternate-background : transparent;
                accessible-role: list-item;
                accessible-label: hit.kind == 0 ? "第 " + hit.line + " 行 " + hit.content : hit.content;
                accessible-expandable: hit.kind == 1;
                accessible-expanded: hit.kind == 1 && hit.line == "▾";
                accessible-item-selected: root.start + i == root.current;
                accessible-action-default => { root.use(root.start + i); }
                for spot in hit.spots: Rectangle {
                    x: parent.left + root.cell * spot.from; width: max(2px, root.cell * (spot.to - spot.from)); background: root.mark;
                }
                Text {
                    x: 0px; width: hit.kind == 1 ? 24px : 84px; font-family: root.mono; font-size: 14px;
                    horizontal-alignment: right; vertical-alignment: center;
                    color: Palette.foreground; opacity: hit.kind == 1 ? 1 : 0.7; text: hit.line;
                }
                for run in row.parts: Text {
                    x: parent.left + root.cell * run.column;
                    font-family: run.control ? root.control-font : run.wide ? root.cjk : root.mono;
                    font-size: run.control ? root.control : run.wide ? 2 * root.cell : 16px;
                    font-weight: hit.kind == 1 ? 600 : 400;
                    horizontal-alignment: TextHorizontalAlignment.left; vertical-alignment: center; color: Palette.foreground; text: run.content;
                }
                over := TouchArea { clicked => { root.focus(); root.use(root.start + i); } }
                // The name of the file is at the end of its path.
                if root.open && hit.kind != 0 && row.end > root.width - 17px: Tooltip { Whole { text: hit.content; pointer-x: over.mouse-x; pointer-y: row.y + over.mouse-y; wide: root.width; high: root.height - 14px; } }
            }
        }
        Rail {
            x: parent.width - 17px; y: 38px; width: 17px; height: parent.height - 38px;
            visible: root.total > root.shown;
            fraction: root.first / max(1, root.total - root.shown);
            seek(f) => { root.scroll(round(f * (root.total - root.shown))); }
        }
        Rectangle { y: 0px; height: 1px; background: Palette.border; }
        TouchArea {
            y: 0px; height: 6px;
            mouse-cursor: ns-resize;
            moved => { root.resize(root.size - self.mouse-y + self.pressed-y); }
        }
        if root.locked: TouchArea { }
    }

    // The right edge of the side bar, to make that wider.
    component Edge inherits Rectangle {
        in-out property <length> size;
        width: 6px;
        Rectangle { x: 5px; width: 1px; background: Palette.border; }
        TouchArea {
            mouse-cursor: ew-resize;
            moved => { root.size = clamp(root.size + self.mouse-x - self.pressed-x, 220px, 480px); }
        }
    }

    export component Pad inherits Window {
        title: root.label == "" ? "Stratapad" : (root.dirty ? "● " : "") + root.full + "  —  Stratapad";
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
        // The name with its folder.
        in property <string> full;
        in property <[Tab]> tabs;
        in property <int> active;
        in property <int> active-index;
        callback tabs-changed();
        callback select-tab(int);
        callback move-tab(int, int);
        callback close-tab(int);
        callback close-tabs(bool);
        callback next-tab(bool);
        callback reopen-tab();
        callback new-file();
        in property <[string]> recent;
        in property <[string]> recent-titles;
        callback open-recent(int);
        // The files of the last time are still being looked up.
        in property <bool> starting;
        // The document in front has a place in some folder.
        in property <bool> placed;
        callback loaded();
        callback trouble(string);
        // The document is a former version of a file.
        in property <bool> old;
        // The side bar shows nothing, the bookmarks, the former versions or the search in a folder.
        in-out property <int> panel;
        private property <length> side-width: 280px;
        in-out property <int> picked: -1;
        callback panel-changed();
        changed panel => {
            root.picked = -1;
            root.panel-changed();
            if (root.panel == 0) { root.focus-document(); } else if (root.panel != 3) { side.focus(); }
        }
        in property <[MarkRow]> mark-rows;
        in property <string> marks-note;
        callback mark(int);
        callback next-mark(bool);
        callback clear-marks();
        // The search bar, its line for the replacement and the list of matches.
        in-out property <bool> finding;
        in-out property <bool> replacing;
        in-out property <bool> listing;
        out property <bool> listed: root.finding && root.listing && root.opened && !root.far;
        in-out property <string> query <=> query.text;
        in-out property <bool> match-case;
        in-out property <bool> whole-word;
        in-out property <bool> regex;
        in property <string> find-note;
        in property <bool> find-wrong;
        in property <bool> find-busy;
        // A short text that is selected in the document.
        in property <string> selection;
        in property <[Hit]> hits;
        in-out property <int> list-first;
        // The first of the rows that are there, while others are on their way.
        in property <int> list-start;
        in property <int> list-total;
        in property <string> list-lines;
        in-out property <int> list-current;
        // How high the reader wants the list, and what the window has room for.
        private property <length> list-wanted: 200px;
        private property <length> list-size: 200px;
        out property <int> list-rows: max(1, floor((root.list-size - 38px) / root.line-height-px));
        // The numbers are on the left and the rail is on the right.
        out property <int> list-cols: max(1, floor((results.width - 113px) / root.cell));
        callback find-changed();
        callback find-next(bool);
        callback replace(string);
        callback replace-all(string);
        callback stop-search();
        callback list-to(int);
        callback go-match(int);
        callback export();
        pure callback escape(string) -> string;
        changed query => { root.find-changed(); }
        changed match-case => { root.find-changed(); }
        changed whole-word => { root.find-changed(); }
        changed regex => { root.find-changed(); }
        changed finding => {
            if (root.finding) { root.far-next = false; }
            root.find-changed();
        }
        changed listing => {
            if (root.listing) { root.far = false; }
            root.find-changed();
        }
        changed list-rows => {
            if (root.listing) { root.find-changed(); }
            if (root.far) { root.far-moved(); }
        }
        changed list-cols => { if (root.far) { root.far-moved(); } }
        // The search in the files of a folder, and whether its list is shown.
        in-out property <bool> far;
        // F3 goes on with that after a file of the list was opened.
        in-out property <bool> far-next;
        callback take-far();
        in-out property <string> far-query <=> far-text.text;
        in-out property <bool> far-case;
        in-out property <bool> far-word;
        in-out property <bool> far-regex;
        in-out property <string> far-folder;
        in-out property <string> far-names <=> names.text;
        in-out property <bool> far-deep: true;
        in-out property <bool> far-tracked: true;
        in-out property <string> far-most <=> most.text;
        in property <string> far-note;
        // Where the results are from. The reader may have picked another folder since.
        in property <string> far-place;
        in property <bool> far-wrong;
        in property <bool> far-busy;
        in property <[Hit]> far-hits;
        in-out property <int> far-first;
        in property <int> far-start;
        in property <int> far-total;
        in-out property <int> far-current: -1;
        // What is less often needed.
        private property <bool> far-more;
        callback hunt();
        callback stop-hunt();
        callback far-moved();
        callback far-ready();
        callback use-far(int);
        callback export-far();
        callback pick-far();
        // The folder of the document is the first one to look at.
        callback open-far();
        changed far => {
            if (root.far) { root.listing = false; root.far-moved(); }
            root.find-changed();
        }
        public function open-hunt() {
            if (root.selection != "") { far-text.text = root.far-regex ? root.escape(root.selection) : root.selection; }
            root.open-far();
            root.panel = 3;
            far-text.focus();
            far-text.select-all();
        }
        public function focus-far() { far-results.focus(); }
        function scroll-far(row: int) {
            root.far-first = clamp(row, 0, max(0, root.far-total - root.list-rows));
            root.far-moved();
        }
        function go-far(row: int) {
            if (root.far-total == 0) { return; }
            root.far-current = clamp(row, 0, root.far-total - 1);
            root.scroll-far(clamp(root.far-first, root.far-current - root.list-rows + 1, root.far-current));
        }
        public function open-find(replace: bool) {
            if (root.selection != "") { query.text = root.regex ? root.escape(root.selection) : root.selection; }
            root.finding = true;
            if (replace) { root.replacing = true; }
            query.focus();
            query.select-all();
        }
        public function focus-list() { results.focus(); }
        public function close-find() {
            // The button for that goes, too. It may not even be there yet.
            root.stop-search();
            root.finding = false;
            root.listing = false;
            root.focus-document();
        }
        function step-find(forward: bool) {
            // Go on with what was found in the folder.
            if (root.far && (query.text == "" || (root.far-next && !root.finding))) { root.take-far(); }
            if (query.text == "") { root.open-find(false); return; }
            root.finding = true;
            root.find-next(forward);
        }
        function list-all() {
            if (query.text == "") { root.open-find(false); return; }
            root.finding = true;
            root.listing = true;
        }
        // Leave room for the document.
        function size-list(size: length) {
            root.list-wanted = size;
            root.list-size = clamp(size, 110px, max(110px, root.height - 330px));
        }
        changed height => { root.size-list(root.list-wanted); }
        function scroll-list(row: int) {
            root.list-first = clamp(row, 0, max(0, root.list-total - root.list-rows));
            root.list-to(root.list-first);
        }
        function go-row(row: int) {
            if (root.list-total == 0) { return; }
            root.list-current = clamp(row, 0, root.list-total - 1);
            root.go-match(root.list-current);
        }
        in property <[VersionRow]> versions;
        in property <string> versions-note;
        callback view-version(int);
        callback restore-version(int);
        callback original-found();
        in-out property <bool> privacy;
        changed privacy => {
            root.refusal = "";
            root.focus-document();
            if (root.privacy) { root.read-settings(); }
        }
        callback read-settings();
        callback settings-read(int, bool, bool, bool, [string]);
        // Why the last rule was not taken.
        property <string> refusal;
        in property <string> settings-folder;
        in property <string> data-folder;
        in property <bool> restore;
        in property <bool> history;
        in property <[string]> exclude;
        callback set-restore(bool);
        callback set-history(bool);
        callback add-exclude(string) -> string;
        callback exclude-current(bool);
        callback remove-exclude(int);
        callback clear-recent();
        callback show-folder(bool);
        // Something else is in front of the document.
        out property <bool> covered: root.asking || root.about || root.privacy;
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
        // A key while the document has the focus.
        function press(text: string, modifiers: KeyboardModifiers) -> bool {
            if (text == Key.Escape && root.finding) { root.close-find(); return true; }
            return root.key(text, modifiers);
        }
        callback point(int, int, bool);
        callback word(int, int);
        callback save-done(int, int, string, bool);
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
            scale: 1px / 1phx, left: view.absolute-position.x, top: view.absolute-position.y, width: view.width - 17px,
            rows: root.rows,
            cell: root.cell, control: root.control-size,
            visible: root.opened && !root.covered,
            ink: Palette.foreground, paper: Palette.background, gutter: Palette.alternate-background,
            select: #1a9c8f60, mark: #d98a00, found: #d98a0059, teal: #1a9c8f,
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
            else if (root.privacy) { page.focus(); }
            else if (root.editable) { proxy.focus(); }
            else { nav.focus(); }
        }
        changed rows => { root.scroll(0); }
        changed cols => { root.scroll(0); }
        in property <bool> ime-control;
        // Line numbers are plain digits, which an input method would turn into phonetic symbols.
        out property <bool> digits: entry.has-focus;
        out property <bool> writing: proxy.has-focus;
        private property <bool> free: !root.composing && !root.covered;
        // The saved settings would replace what is changed before they are there.
        out property <bool> adjustable: root.free && !root.starting;
        // These shortcuts belong to the line number field while it is in use.
        private property <bool> text-keys: root.ready && root.free && !root.digits && !root.searching;
        private property <bool> searching: query.has-focus || other.has-focus || far-text.has-focus || names.has-focus || most.has-focus;
        // What a list has the keys for is not the selection in the text.
        private property <bool> on-list: results.has-focus || far-results.has-focus || side.has-focus;
        // An input method is at work in one of the fields.
        in property <bool> drafting;
        callback bypass-ime();
        changed digits => { if (root.digits) { root.bypass-ime(); } }
        out property <bool> composing: proxy.preedit-text != "" || (root.drafting && root.searching) || root.ime-control;
        MenuBar {
            Menu {
                title: "檔案";
                MenuItem { enabled: root.free; title: "新增文件"; shortcut: @keys(Control + N); activated => { root.new-file(); } }
                MenuItem { enabled: root.free; title: "開啟檔案…"; shortcut: @keys(Control + O); activated => { root.open-file(); } }
                Menu {
                    title: "最近開啟";
                    enabled: root.free && root.recent.length > 0;
                    for path[i] in root.recent-titles: MenuItem { title: path; activated => { root.open-recent(i); } }
                }
                MenuSeparator { }
                MenuItem { enabled: root.opened && root.free; title: "儲存"; shortcut: @keys(Control + S); activated => { root.save(); } }
                MenuItem { enabled: root.ready && root.free; title: "另存新檔…"; shortcut: @keys(Control + Shift + S); activated => { root.save-as(); } }
                MenuItem { enabled: root.opened && root.free; title: "重新載入"; activated => { root.reload(""); } }
                MenuSeparator { }
                MenuItem { enabled: root.opened && root.free; title: "關閉分頁"; shortcut: @keys(Control + W); activated => { root.close-tab(root.active); } }
                MenuItem { enabled: root.tabs.length > 1 && root.free; title: "關閉其他分頁"; activated => { root.close-tabs(false); } }
                MenuItem { enabled: root.opened && root.free; title: "關閉全部分頁"; activated => { root.close-tabs(true); } }
                MenuItem { enabled: root.free; title: "重新開啟關閉的分頁"; shortcut: @keys(Control + Shift + T); activated => { root.reopen-tab(); } }
                MenuSeparator { }
                if !root.mac: MenuItem { enabled: root.free; title: "結束"; activated => { root.close-window(); } }
                // The system's own item would quit without asking about unsaved changes.
                if root.mac: MenuItem { role: quit; title: "結束 Stratapad"; activated => { root.close-window(); } }
            }
            Menu {
                title: "編輯";
                MenuItem { enabled: root.text-keys && root.editable; title: "復原"; shortcut: @keys(Control + Z); activated => { root.run("undo"); } }
                if !root.mac: MenuItem { enabled: root.text-keys && root.editable; title: "重做"; shortcut: @keys(Control + Y); activated => { root.run("redo"); } }
                if root.mac: MenuItem { enabled: root.text-keys && root.editable; title: "重做"; shortcut: @keys(Control + Shift + Z); activated => { root.run("redo"); } }
                MenuSeparator { }
                MenuItem { enabled: root.text-keys && root.editable && !root.on-list; title: "剪下"; shortcut: @keys(Control + X); activated => { root.run("cut"); } }
                MenuItem { enabled: root.text-keys; title: "複製"; shortcut: @keys(Control + C); activated => { root.run("copy"); } }
                MenuItem { enabled: root.text-keys && root.editable && !root.on-list; title: "貼上"; shortcut: @keys(Control + V); activated => { root.run("paste"); } }
                MenuItem { enabled: root.text-keys; title: "全選"; shortcut: @keys(Control + A); activated => { root.run("all"); } }
                MenuSeparator { }
                MenuItem { enabled: root.ready && root.free; title: root.editable ? "改為唯讀" : "允許編輯"; activated => { root.allow(!root.editable); } }
            }
            Menu {
                title: "檢視";
                if !root.mac: MenuItem { enabled: root.opened && root.free; title: "跳至行號…"; shortcut: @keys(Control + G); activated => { entry.focus(); } }
                // There the other key finds the next match.
                if root.mac: MenuItem { enabled: root.opened && root.free; title: "跳至行號…"; shortcut: @keys(Control + L); activated => { entry.focus(); } }
                MenuItem { enabled: root.opened && root.free; title: "文件開頭"; shortcut: @keys(Control + Home); activated => { root.edge(false); } }
                MenuItem { enabled: root.opened && root.free; title: "文件結尾"; shortcut: @keys(Control + End); activated => { root.edge(true); } }
                MenuItem { enabled: root.tabs.length > 1 && root.free; title: "下一個分頁"; shortcut: @keys(Control + Tab); activated => { root.next-tab(true); } }
                MenuItem { enabled: root.tabs.length > 1 && root.free; title: "上一個分頁"; shortcut: @keys(Control + Shift + Tab); activated => { root.next-tab(false); } }
                MenuItem { enabled: root.opened && root.free; title: "本機歷史"; activated => { root.panel = root.panel == 2 ? 0 : 2; } }
                MenuItem { enabled: root.log && root.free; title: root.following ? "停止跟隨" : "跟隨檔尾"; activated => { root.follow(); } }
                Menu { title: "佈景主題";
                    MenuItem { title: "跟隨系統"; activated => { Palette.color-scheme = ColorScheme.unknown; } }
                    MenuItem { title: "淺色"; activated => { Palette.color-scheme = ColorScheme.light; } }
                    MenuItem { title: "深色"; activated => { Palette.color-scheme = ColorScheme.dark; } }
                }
            }
            Menu {
                title: "搜尋";
                MenuItem { enabled: root.opened && root.free; title: "搜尋…"; shortcut: @keys(Control + F); activated => { root.open-find(false); } }
                if !root.mac: MenuItem { enabled: root.opened && root.free; title: "下一筆"; shortcut: @keys(F3); activated => { root.step-find(true); } }
                if !root.mac: MenuItem { enabled: root.opened && root.free; title: "上一筆"; shortcut: @keys(Shift + F3); activated => { root.step-find(false); } }
                if root.mac: MenuItem { enabled: root.opened && root.free; title: "下一筆"; shortcut: @keys(Control + G); activated => { root.step-find(true); } }
                if root.mac: MenuItem { enabled: root.opened && root.free; title: "上一筆"; shortcut: @keys(Control + Shift + G); activated => { root.step-find(false); } }
                MenuItem { enabled: root.opened && root.free; title: "列出全部"; activated => { root.list-all(); } }
                MenuItem { enabled: root.free; title: "在資料夾中搜尋…"; shortcut: @keys(Control + Shift + F); activated => { root.open-hunt(); } }
                MenuItem {
                    enabled: (root.far ? root.far-total > 0 : root.listed && root.list-total > 0) && root.free;
                    title: "匯出搜尋結果…";
                    activated => { if (root.far) { root.export-far(); } else { root.export(); } }
                }
                MenuSeparator { }
                if !root.mac: MenuItem { enabled: root.opened && root.free; title: "取代…"; shortcut: @keys(Control + H); activated => { root.open-find(true); } }
                if root.mac: MenuItem { enabled: root.opened && root.free; title: "取代…"; shortcut: @keys(Control + Alt + F); activated => { root.open-find(true); } }
            }
            Menu {
                title: "書籤";
                MenuItem { enabled: root.opened && root.free; title: "切換書籤"; shortcut: @keys(Control + F2); activated => { root.mark(-1); } }
                MenuItem { enabled: root.opened && root.free; title: "下一個書籤"; shortcut: @keys(F2); activated => { root.next-mark(true); } }
                MenuItem { enabled: root.opened && root.free; title: "上一個書籤"; shortcut: @keys(Shift + F2); activated => { root.next-mark(false); } }
                MenuItem { enabled: root.opened && root.free; title: "書籤清單"; activated => { root.panel = root.panel == 1 ? 0 : 1; } }
                MenuItem { enabled: root.opened && root.free; title: "清除全部書籤"; activated => { root.clear-marks(); } }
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
                title: "設定";
                MenuItem { enabled: root.adjustable; title: "資料與隱私…"; activated => { root.privacy = true; } }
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
                    if root.old : Button { text: "另存新檔…"; clicked => { root.save-as(); root.focus-document(); } }
                    if root.old : Button { text: "還原此版本…"; clicked => { root.restore-version(-1); } }
                    if root.opened && !root.old : Button { text: root.saving ? "儲存中…" : "儲存"; enabled: (root.dirty || root.conflict) && !root.saving; clicked => { root.save(); root.focus-document(); } }
                    Rectangle { horizontal-stretch: 1; }
                    if root.opened : Button { text: "搜尋"; checkable: true; checked: root.finding; property <bool> open: root.finding; changed open => { self.checked = self.open; } clicked => { if (root.finding) { root.close-find(); } else { root.open-find(false); } } }
                    if root.opened : Button { text: "書籤"; checkable: true; checked: root.panel == 1; property <int> open: root.panel; changed open => { self.checked = self.open == 1; } clicked => { root.panel = root.panel == 1 ? 0 : 1; } }
                    if root.opened : Button { text: "歷史"; checkable: true; checked: root.panel == 2; property <int> open: root.panel; changed open => { self.checked = self.open == 2; } clicked => { root.panel = root.panel == 2 ? 0 : 2; } }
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
            strip := Rectangle {
                height: root.tabs.length > 0 ? 34px : 0px;
                visible: root.tabs.length > 0;
                clip: true;
                background: Palette.alternate-background;
                property <length> tab-width: 180px;
                property <length> hidden-width: max(0px, root.tabs.length * self.tab-width - self.width);
                property <length> offset;
                property <length> shown: clamp(self.offset, 0px, self.hidden-width);
                property <int> from: -1;
                property <int> to;
                property <int> pointed: -1;
                property <int> front: root.active-index;
                // Keep the active tab in sight.
                function follow() {
                    let left = self.front * self.tab-width;
                    self.offset = clamp(self.shown, left + self.tab-width - self.width, max(left, 0px));
                }
                changed front => { self.follow(); }
                changed width => { self.follow(); }
                TouchArea {
                    scroll-event(e) => {
                        strip.offset = clamp(strip.shown - e.delta-y - e.delta-x, 0px, strip.hidden-width);
                        accept
                    }
                }
                for tab[i] in root.tabs: TabItem {
                    x: i * strip.tab-width - strip.shown;
                    height: parent.height;
                    tab: tab;
                    key: root.mac ? "⌘W" : "Ctrl+W";
                    active: i == root.active-index;
                    locked: root.composing || root.covered;
                    choose => { root.select-tab(tab.id); }
                    close => { root.close-tab(tab.id); }
                    changed hovered => {
                        if (self.hovered) { strip.pointed = i; } else if (strip.pointed == i) { strip.pointed = -1; }
                    }
                    drag(far) => {
                        strip.from = i;
                        strip.to = clamp(round((i * strip.tab-width + far) / strip.tab-width), 0, root.tabs.length - 1);
                    }
                    drop => {
                        let from = strip.from;
                        strip.from = -1;
                        if (from >= 0 && from != strip.to) { root.move-tab(from, strip.to); }
                    }
                }
                if strip.from >= 0: Rectangle {
                    x: (strip.to > strip.from ? strip.to + 1 : strip.to) * strip.tab-width - strip.shown - 1px;
                    width: 3px; background: #1a9c8f;
                }
            }
            // It keeps its fields while it is closed, so that F3 goes on.
            bar := Rectangle {
                property <bool> open: root.finding && root.opened;
                height: self.open ? fields.preferred-height : 0px;
                visible: self.open;
                clip: true;
                background: Palette.alternate-background;
                fields := VerticalLayout {
                    padding: 6px; padding-left: 8px; padding-right: 8px; spacing: 6px;
                    height: self.preferred-height;
                    HorizontalLayout {
                        spacing: 4px;
                        Chip { text: root.replacing ? "▲" : "▼"; name: "顯示或隱藏取代"; key: root.mac ? "⌥⌘F" : "Ctrl+H"; toggles: true; on: root.replacing; clicked => { root.replacing = !root.replacing; } }
                        query := LineEdit {
                            enabled: bar.open;
                            placeholder-text: "搜尋文字";
                            horizontal-stretch: 2;
                            key-pressed(ev) => {
                                if (ev.text == Key.Return) { root.find-next(!ev.modifiers.shift); return accept; }
                                if (ev.text == Key.Escape) { root.close-find(); return accept; }
                                reject
                            }
                        }
                        Chip { text: "Aa"; name: "區分大小寫"; toggles: true; on: root.match-case; clicked => { root.match-case = !root.match-case; } }
                        Chip { text: "整字"; name: "只找完整的字"; toggles: true; on: root.whole-word; clicked => { root.whole-word = !root.whole-word; } }
                        Chip { text: ".*"; name: "正規表示式"; toggles: true; on: root.regex; clicked => { root.regex = !root.regex; } }
                        Chip { text: "↑"; name: "上一筆"; key: root.mac ? "⇧⌘G" : "Shift+F3"; enabled: query.text != ""; clicked => { root.find-next(false); } }
                        Chip { text: "↓"; name: "下一筆"; key: root.mac ? "⌘G" : "F3"; enabled: query.text != ""; clicked => { root.find-next(true); } }
                        Chip { text: "列出全部"; name: "列出全部"; toggles: true; on: root.listing; clicked => { root.listing = !root.listing; } }
                        Text { text: root.find-wrong ? "" : root.find-note; vertical-alignment: center; overflow: elide; min-width: 0px; horizontal-stretch: 1; }
                        if root.find-busy: Chip { text: "停止"; name: "停止搜尋"; clicked => { root.stop-search(); } }
                        Chip { text: "×"; name: "關閉搜尋"; key: "Esc"; clicked => { root.close-find(); } }
                    }
                    if root.find-wrong: Text { text: root.find-note; wrap: word-wrap; font-weight: 600; }
                    HorizontalLayout {
                        property <bool> open: root.replacing;
                        height: self.open ? 32px : 0px;
                        visible: self.open;
                        spacing: 4px; padding-left: 34px;
                        other := LineEdit {
                            enabled: bar.open && root.replacing;
                            placeholder-text: root.regex ? "取代為（$1 代表第一個群組）" : "取代為";
                            horizontal-stretch: 2;
                            key-pressed(ev) => {
                                if (ev.text == Key.Return) { root.replace(self.text); return accept; }
                                if (ev.text == Key.Escape) { root.close-find(); return accept; }
                                reject
                            }
                        }
                        Chip { text: "取代"; name: "取代這一筆"; enabled: query.text != "" && root.editable; clicked => { root.replace(other.text); } }
                        Chip { text: "全部取代"; name: "全部取代"; enabled: query.text != "" && root.editable; clicked => { root.replace-all(other.text); } }
                        Text { text: root.editable || !root.ready ? "" : "目前不能編輯，無法取代"; vertical-alignment: center; overflow: elide; min-width: 0px; horizontal-stretch: 1; }
                    }
                }
                if root.composing: TouchArea { }
            }
            if root.read-error != "": Rectangle {
                // A longer message scrolls instead of losing its ends.
                height: clamp(message.preferred-height + 20px, 62px, 160px); background: Palette.background;
                // Tinting the theme keeps the text and buttons readable in both.
                Rectangle { background: #ff8c1a33; }
                HorizontalLayout {
                    padding: 10px; spacing: 8px;
                    messages := ScrollView {
                        horizontal-stretch: 1; min-height: 0px;
                        content-width: self.width; content-height: max(self.height, message.preferred-height);
                        message := Text {
                            // The rest is for the scroll bar.
                            x: 0px; width: messages.width - 14px; height: messages.content-height;
                            text: root.read-error; wrap: word-wrap; vertical-alignment: center;
                            changed text => { messages.content-y = 0px; }
                        }
                    }
                    if root.opened: VerticalLayout {
                        alignment: start;
                        Button { height: 42px; text: "重新載入"; clicked => { root.reload(""); } }
                    }
                    VerticalLayout {
                        alignment: start;
                        Button { height: 42px; text: "關閉提示"; clicked => { root.read-error = ""; root.focus-document(); } }
                    }
                }
            }
            HorizontalLayout {
            vertical-stretch: 1;
            side := FocusScope {
                property <bool> open: root.panel == 1 || root.panel == 2;
                width: self.open ? root.side-width : 0px;
                visible: self.open;
                enabled: self.open;
                property <int> count: root.panel == 1 ? root.mark-rows.length : root.versions.length;
                function use() {
                    if (root.picked < 0 || root.picked >= self.count) { return; }
                    if (root.panel == 1) { root.jump(root.mark-rows[root.picked].line); }
                    else { root.view-version(root.picked); }
                }
                key-pressed(ev) => {
                    if (ev.text == Key.Escape) { root.panel = 0; return accept; }
                    if (ev.text == Key.DownArrow) { root.picked = min(root.picked + 1, self.count - 1); return accept; }
                    if (ev.text == Key.UpArrow) { root.picked = max(root.picked - 1, 0); return accept; }
                    if (ev.text == Key.Return) { self.use(); return accept; }
                    reject
                }
                Rectangle { background: Palette.background; }
                VerticalLayout {
                    padding: 8px; spacing: 6px;
                    HorizontalLayout {
                        spacing: 6px;
                        Text { text: root.panel == 1 ? "書籤" : "本機歷史"; font-weight: 600; font-size: 15px; vertical-alignment: center; horizontal-stretch: 1; }
                        Button { text: "關閉"; clicked => { root.panel = 0; } }
                    }
                    if root.panel == 1: HorizontalLayout {
                        spacing: 6px;
                        Button { text: "上一個"; clicked => { root.next-mark(false); } }
                        Button { text: "下一個"; clicked => { root.next-mark(true); } }
                        Button { text: "全部清除"; enabled: root.mark-rows.length > 0; clicked => { root.clear-marks(); } }
                    }
                    if root.panel == 1 && root.mark-rows.length == 0 && root.marks-note == "": Text {
                        text: root.mac ? "沒有書籤。按 ⌘F2 或點行號可加入。" : "沒有書籤。按 Ctrl+F2 或點行號可加入。"; wrap: word-wrap;
                    }
                    if root.panel == 1 && root.marks-note != "": Text { text: root.marks-note; wrap: word-wrap; }
                    if root.panel == 1: ListView {
                        vertical-stretch: 1;
                        for row[i] in root.mark-rows: Item {
                            width: parent.width;
                            lead: row.line; content: row.text; lead-width: 74px; picked: i == root.picked;
                            pick => { root.picked = i; side.focus(); root.jump(row.line); }
                        }
                    }
                    if root.panel == 2 && root.versions-note != "": Text { text: root.versions-note; wrap: word-wrap; }
                    if root.panel == 2: ListView {
                        vertical-stretch: 1;
                        for row[i] in root.versions: Item {
                            width: parent.width;
                            lead: row.when; content: row.size; lead-width: 160px; picked: i == root.picked;
                            pick => { root.picked = i; side.focus(); }
                            use => { side.use(); }
                        }
                    }
                    if root.panel == 2: HorizontalLayout {
                        spacing: 6px;
                        Button { text: "檢視"; enabled: root.picked >= 0 && root.picked < root.versions.length; clicked => { side.use(); } }
                        Button { text: "還原…"; enabled: root.picked >= 0 && root.picked < root.versions.length; clicked => { root.restore-version(root.picked); } }
                    }
                }
                Edge { x: parent.width - 6px; size <=> root.side-width; }
            }
            // It keeps its fields while it is closed.
            hunter := FocusScope {
                property <bool> open: root.panel == 3;
                width: self.open ? root.side-width : 0px;
                visible: self.open;
                enabled: self.open;
                focus-on-tab-navigation: false;
                focus-on-click: false;
                function search() {
                    if (far-text.text == "") { far-text.focus(); } else { root.hunt(); }
                }
                key-pressed(ev) => {
                    if (ev.text == Key.Escape) { root.panel = 0; return accept; }
                    reject
                }
                Rectangle { background: Palette.background; }
                ScrollView {
                    y: 0px;
                    width: parent.width - 6px;
                    height: parent.height - mistake.height;
                    content-width: self.width;
                    content-height: max(self.height, form.preferred-height);
                    form := VerticalLayout {
                        x: 0px; y: 0px; width: hunter.width - 6px;
                        padding: 8px; spacing: 8px; alignment: start;
                        HorizontalLayout {
                            spacing: 6px;
                            Text { text: "在資料夾中搜尋"; font-weight: 600; font-size: 15px; vertical-alignment: center; horizontal-stretch: 1; overflow: elide; min-width: 0px; }
                            Button { text: "關閉"; clicked => { root.panel = 0; } }
                        }
                        far-text := LineEdit { enabled: hunter.open; placeholder-text: "搜尋文字"; accepted => { hunter.search(); } }
                        HorizontalLayout {
                            spacing: 4px; alignment: start;
                            Chip { text: "Aa"; name: "區分大小寫"; toggles: true; on: root.far-case; clicked => { root.far-case = !root.far-case; } }
                            Chip { text: "整字"; name: "只找完整的字"; toggles: true; on: root.far-word; clicked => { root.far-word = !root.far-word; } }
                            Chip { text: ".*"; name: "正規表示式"; toggles: true; on: root.far-regex; clicked => { root.far-regex = !root.far-regex; } }
                        }
                        Text { text: "搜尋範圍（磁碟檔案）"; font-weight: 600; }
                        if root.far-folder != "": Text { text: root.far-folder; wrap: char-wrap; }
                        Button { text: root.far-folder == "" ? "選擇資料夾…" : "更換資料夾…"; clicked => { root.pick-far(); } }
                        names := LineEdit { enabled: hunter.open; placeholder-text: "檔名，例如 *.cs;*.log"; accepted => { hunter.search(); } }
                        CheckBox { text: "包含子資料夾"; checked <=> root.far-deep; }
                        CheckBox { text: "遵循 .gitignore"; checked <=> root.far-tracked; }
                        Chip { text: root.far-more ? "▲ 進階選項" : "▼ 進階選項"; name: self.text; toggles: true; on: root.far-more; clicked => { root.far-more = !root.far-more; } }
                        HorizontalLayout {
                            property <bool> open: root.far-more;
                            height: self.open ? 32px : 0px;
                            visible: self.open;
                            spacing: 6px;
                            Text { text: "略過大於（MB）"; vertical-alignment: center; }
                            most := LineEdit { enabled: hunter.open && root.far-more; text: "100"; input-type: number; placeholder-text: "不限"; horizontal-stretch: 1; accepted => { hunter.search(); } }
                        }
                        Button { primary: true; text: root.far-busy ? "停止" : "搜尋"; enabled: root.far-busy || far-text.text != ""; clicked => { if (root.far-busy) { root.stop-hunt(); } else { hunter.search(); } } }
                        if root.far-note != "" && !root.far-wrong && root.far-place != root.far-folder: Text { text: "以下是 " + root.far-place + " 的結果"; wrap: char-wrap; }
                        if root.far-note != "" && !root.far-wrong: Text { text: root.far-note; wrap: word-wrap; }
                        if !root.far && root.far-total > 0: Button { text: "顯示搜尋結果"; clicked => { root.far = true; } }
                        Text { text: "只搜尋磁碟上的檔案，不含尚未儲存的修改。二進位檔會略過。"; wrap: word-wrap; opacity: 0.8; }
                    }
                }
                // What is wrong shows wherever the fields are scrolled to.
                mistake := Rectangle {
                    visible: root.far-wrong;
                    y: parent.height - self.height;
                    width: parent.width - 6px;
                    height: self.visible ? min(told.preferred-height + 16px, max(parent.height / 2, 60px)) : 0px;
                    background: Palette.alternate-background;
                    clip: true;
                    told := Text { x: 8px; y: 8px; width: parent.width - 16px; text: root.far-wrong ? root.far-note : ""; wrap: word-wrap; font-weight: 600; }
                }
                Edge { x: parent.width - 6px; size <=> root.side-width; }
                if root.composing: TouchArea { }
            }
            view := Rectangle {
                horizontal-stretch: 1; clip: true;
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
                    if d.marked: Rectangle { x: 2px; y: 8px; width: 8px; height: 8px; border-radius: 4px; background: root.surface.teal; }
                    if d.changed: Rectangle { x: 79px; width: 4px; background: root.surface.mark; }
                    for spot in d.found: Rectangle {
                        x: 96px + root.cell * spot.from; width: max(2px, root.cell * (spot.to - spot.from)); background: root.surface.found;
                    }
                    if d.select.to > d.select.from: Rectangle {
                        x: 96px + root.cell * d.select.from; width: root.cell * (d.select.to - d.select.from); background: root.surface.select;
                    }
                    if d.line.to > d.line.from: Rectangle {
                        x: 96px + root.cell * d.line.from; width: root.cell * (d.line.to - d.line.from);
                        y: parent.height - 3px; height: 1.5px; background: Palette.foreground;
                    }
                    if d.caret >= 0: Rectangle {
                        x: 96px + root.cell * d.caret; width: 2px; y: 2px; height: parent.height - 4px; background: Palette.foreground;
                    }
                }
                nav := FocusScope {
                    key-pressed(ev) => { root.press(ev.text, ev.modifiers) ? accept : reject }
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
                    key-pressed(ev) => { root.press(ev.text, ev.modifiers) ? accept : reject }
                    edited => {
                        let text = self.text;
                        self.text = "";
                        root.typed(text);
                    }
                }
                touch := TouchArea {
                    enabled: !root.measuring && !root.asking;
                    // A press on a line number is about its bookmark, not the text.
                    property <bool> marking;
                    mouse-cursor: root.ready && self.mouse-x > 84px ? text : default;
                    property <int> at-row: clamp(floor(self.mouse-y / root.line-height-px), -3, root.rows + 2);
                    property <int> at-column: round((self.mouse-x - 96px) / root.cell);
                    pointer-event(e) => {
                        if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left && root.opened && !root.composing) {
                            root.focus-document();
                            self.marking = self.mouse-x < 84px && !e.modifiers.shift;
                            if (self.marking) {
                                // Below the last whole line there is no number to press.
                                if (self.at-row < root.rows) { root.mark(self.at-row); }
                            } else { root.point(self.at-row, self.at-column, e.modifiers.shift); }
                        }
                    }
                    double-clicked => {
                        if (root.opened && !root.composing && !self.marking) { root.word(self.at-row, floor((self.mouse-x - 96px) / root.cell)); }
                    }
                    changed at-row => { if (self.pressed && !self.marking && !root.composing) { root.point(self.at-row, self.at-column, true); } }
                    changed at-column => { if (self.pressed && !self.marking && !root.composing) { root.point(self.at-row, self.at-column, true); } }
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
                    running: touch.pressed && !touch.marking && root.ready && !root.composing
                        && (touch.at-row < 0 || touch.at-row >= root.rows || touch.mouse-x < 84px || touch.mouse-x > view.width - 17px);
                    triggered => { root.point(touch.at-row, touch.at-column, true); }
                }
                if !root.opened && !root.starting: VerticalLayout {
                    x: 0px; y: 0px; width: parent.width; height: parent.height;
                    alignment: center; spacing: 12px; padding: 12px;
                    Text { font-size: 26px; font-weight: 600; horizontal-alignment: center; text: "Stratapad"; }
                    Text { horizontal-alignment: center; text: "把文字檔拖到這裡，或選取檔案開始閱讀"; }
                    HorizontalLayout {
                        alignment: center; spacing: 8px;
                        Button { primary: true; text: root.mac ? "開啟檔案   ⌘O" : "開啟檔案   Ctrl+O"; clicked => { root.open-file(); } }
                        Button { text: root.mac ? "新增文件   ⌘N" : "新增文件   Ctrl+N"; clicked => { root.new-file(); } }
                        Button { text: "在資料夾中搜尋"; clicked => { root.open-hunt(); } }
                    }
                    if root.recent.length > 0: Text { horizontal-alignment: center; font-weight: 600; text: "最近開啟"; }
                    if root.recent.length > 0: HorizontalLayout {
                        alignment: center;
                        VerticalLayout {
                            width: min(620px, view.width - 24px);
                            for path[i] in root.recent: Rectangle {
                                // The rest is in the menu.
                                visible: i < 8;
                                height: i < 8 ? 30px : 0px;
                                border-radius: 4px;
                                background: recent.has-hover || link.has-focus ? #1a9c8f40 : transparent;
                                accessible-role: button; accessible-label: path;
                                accessible-action-default => { root.open-recent(i); }
                                link := FocusScope {
                                    enabled: i < 8;
                                    key-pressed(ev) => {
                                        if (ev.text == Key.Return || ev.text == Key.Space) { root.open-recent(i); return accept; }
                                        reject
                                    }
                                }
                                recent := TouchArea { mouse-cursor: pointer; clicked => { root.open-recent(i); } }
                                Text { x: 10px; width: parent.width - 20px; text: path; overflow: elide; vertical-alignment: center; }
                            }
                        }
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
            }
            }
            results := Results {
                open: root.listed;
                size: root.list-size;
                hits: root.hits; start: root.list-start; total: root.list-total; current: root.list-current;
                first: root.list-first; shown: root.list-rows;
                note: root.list-total == 0 ? root.find-note : root.list-lines + " 行   ·   " + root.find-note;
                busy: root.find-busy; locked: root.composing;
                mono: root.mono; cjk: root.cjk; control-font: control-measure.font-family;
                line-size: root.line-height-px; cell: root.cell; control: root.control-size; mark: root.surface.found;
                runs(s) => { root.runs(s) }
                scroll(row) => { root.scroll-list(row); }
                go(row) => { root.go-row(row); }
                use(row) => { root.go-row(row); }
                enter => { root.focus-document(); }
                close => { root.listing = false; root.focus-document(); }
                stop => { root.stop-search(); }
                export => { root.export(); }
                resize(size) => { root.size-list(size); }
            }
            // The same for the files of a folder. Going through it opens nothing.
            far-results := Results {
                open: root.far;
                size: root.list-size;
                hits: root.far-hits; start: root.far-start; total: root.far-total; current: root.far-current;
                first: root.far-first; shown: root.list-rows;
                note: root.far-wrong ? "" : root.far-note; place: root.far-place;
                busy: root.far-busy; locked: root.composing;
                mono: root.mono; cjk: root.cjk; control-font: control-measure.font-family;
                line-size: root.line-height-px; cell: root.cell; control: root.control-size; mark: root.surface.found;
                runs(s) => { root.runs(s) }
                scroll(row) => { root.scroll-far(row); }
                go(row) => { root.go-far(row); }
                use(row) => { root.go-far(row); root.use-far(row); self.focus(); }
                enter => { if (root.far-current >= 0) { root.go-far(root.far-current); root.use-far(root.far-current); } }
                close => { root.far = false; root.focus-document(); }
                stop => { root.stop-hunt(); }
                export => { root.export-far(); }
                resize(size) => { root.size-list(size); }
            }
            Rectangle {
                height: 38px; background: Palette.alternate-background;
                HorizontalLayout {
                    padding-left: 12px; padding-right: 12px; padding-top: 3px; padding-bottom: 3px; spacing: 12px;
                    Text { vertical-alignment: center; font-size: 13px; overflow: elide; min-width: 0px;
                        text: strip.pointed >= 0 && strip.pointed < root.tabs.length ? root.tabs[strip.pointed].tip : root.status;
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
                    Text { text: "Stratapad   ·   M6"; horizontal-alignment: center; font-size: 22px; }
                    AboutSlint { height: 112px; }
                    HorizontalLayout {
                        alignment: center;
                        Button { text: "關閉"; clicked => { root.about = false; } }
                    }
                }
            }
        }
        page := FocusScope {
            visible: root.privacy;
            enabled: root.privacy;
            key-pressed(ev) => {
                if (ev.text == Key.Escape) { root.privacy = false; }
                accept
            }
            if root.privacy: Rectangle {
                background: Palette.background;
                TouchArea { }
                VerticalLayout {
                    padding: 20px; spacing: 10px;
                    HorizontalLayout {
                        Text { text: "資料與隱私"; font-size: 20px; font-weight: 600; vertical-alignment: center; horizontal-stretch: 1; }
                        Button { text: "完成"; primary: true; clicked => { root.privacy = false; } }
                    }
                    // The page covers the strip that has it, too.
                    if root.read-error != "": Text { wrap: word-wrap; font-weight: 600; text: root.read-error; }
                    ScrollView {
                        vertical-stretch: 1;
                        VerticalLayout {
                            alignment: start; spacing: 10px; padding-right: 16px;
                            Text { text: "資料位置"; font-weight: 600; }
                            Text { wrap: word-wrap; text: "設定和資料只存在這部電腦目前帳戶的資料夾，不會寫到程式旁或你的專案，也不會上傳。移除程式後這些資料仍會保留。"; }
                            HorizontalLayout {
                                spacing: 8px;
                                Text { text: "設定：" + root.settings-folder; vertical-alignment: center; overflow: elide; horizontal-stretch: 1; min-width: 0px; }
                                Button { text: "開啟設定資料夾"; clicked => { root.show-folder(false); } }
                            }
                            HorizontalLayout {
                                spacing: 8px;
                                Text { text: "資料：" + root.data-folder; vertical-alignment: center; overflow: elide; horizontal-stretch: 1; min-width: 0px; }
                                Button { text: "開啟資料夾"; clicked => { root.show-folder(true); } }
                            }
                            Text { text: "啟動"; font-weight: 600; }
                            CheckBox { text: "啟動時還原上次開啟的檔案、位置和書籤"; checked: root.restore; toggled => { root.set-restore(self.checked); } }
                            Text { text: "本機歷史"; font-weight: 600; }
                            CheckBox { text: "儲存前保留舊版"; checked: root.history; toggled => { root.set-history(self.checked); } }
                            Text { wrap: word-wrap; text: "舊版可能含有原始碼或機密內容。每個檔案最多 50 版，保留 30 天，單檔上限 10 MB，總容量 1 GB。關閉後，已保留的版本仍留在資料夾，直到期滿。本機歷史不能取代備份，也不保證當機後能復原。"; }
                            Text { text: "不保留舊版的檔案"; font-weight: 600; }
                            Text { wrap: word-wrap; text: "二進位檔、常見的金鑰和密碼檔（例如 .env、*.pem、*.key、.ssh 資料夾）以及含有私密金鑰的內容一律不保留。加入排除不會刪除已保留的版本。"; }
                            for entry-text[i] in root.exclude: HorizontalLayout {
                                spacing: 8px;
                                Text { text: entry-text; vertical-alignment: center; overflow: elide; horizontal-stretch: 1; min-width: 0px; }
                                Button { text: "移除"; clicked => { root.remove-exclude(i); } }
                            }
                            HorizontalLayout {
                                spacing: 8px;
                                rule := LineEdit {
                                    placeholder-text: "檔名規則或完整路徑，例如 *.sql"; horizontal-stretch: 1;
                                    accepted => { root.refusal = root.add-exclude(self.text); if (root.refusal == "") { self.text = ""; } }
                                    edited => { root.refusal = ""; }
                                }
                                Button { text: "加入"; enabled: rule.text != ""; clicked => { rule.accepted(rule.text); } }
                                Button { text: "排除目前檔案"; enabled: root.placed; clicked => { root.exclude-current(false); } }
                                Button { text: "排除所在資料夾"; enabled: root.placed; clicked => { root.exclude-current(true); } }
                            }
                            if root.refusal != "": Text { wrap: word-wrap; font-weight: 600; text: root.refusal; }
                            Text { text: "最近開啟"; font-weight: 600; }
                            HorizontalLayout {
                                spacing: 8px;
                                Text { wrap: word-wrap; vertical-alignment: center; horizontal-stretch: 1; min-width: 0px;
                                    text: root.recent.length == 0 ? "清單是空的。" : "清單有 " + root.recent.length + " 個檔案。清除清單不會刪除檔案或舊版。"; }
                                Button { text: "清除清單"; enabled: root.recent.length > 0; clicked => { root.clear-recent(); } }
                            }
                        }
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
                if (ev.text == Key.DownArrow) { asked.content-y = min(0px, max(asked.height - asked.content-height, asked.content-y - 60px)); }
                if (ev.text == Key.UpArrow) { asked.content-y = min(0px, asked.content-y + 60px); }
                accept
            }
            Rectangle { background: #00000066; TouchArea { } }
            Rectangle {
                x: (parent.width - self.width) / 2; y: (parent.height - self.height) / 2;
                width: min(520px, parent.width - 40px); height: min(question.preferred-height, parent.height - 40px);
                background: Palette.background; border-radius: 8px;
                border-width: 1px; border-color: Palette.border;
                question := VerticalLayout {
                    padding: 24px; padding-right: 8px; spacing: 20px;
                    asked := ScrollView {
                        min-height: 0px; preferred-height: words.preferred-height;
                        content-width: self.width; content-height: words.preferred-height;
                        words := Text {
                            x: 0px; width: asked.width - 16px;
                            text: root.question; wrap: word-wrap; font-size: 15px;
                            changed text => { asked.content-y = 0px; }
                        }
                    }
                    HorizontalLayout {
                        alignment: end; spacing: 8px; padding-right: 16px;
                        for label[i] in root.choices: Button {
                            text: label; primary: i == root.choice; clicked => { root.answer(i); }
                        }
                    }
                }
            }
        }
    }
}
