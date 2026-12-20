# Stratapad v3.0｜產品規格與開發計畫

原始規格由 @Brian 於 2026-12-18 撰寫。v3.0 為已確認的方案 B，涵蓋 **3 個產品版本、23 個功能群組、31 個里程碑**。以下均為規劃與驗收要求，實作與量測結果須另附證據。核准文件不會自動啟動 M0。

## 產品範圍

用同一份 Rust + Slint 程式碼支援 Windows 與 macOS。開啟 1GB log 要立即可讀，閱讀時保持低記憶體與近零閒置 CPU。開啟專案才按需求提供程式碼、Git 與工具鏈服務。第一次使用即可找到主要操作，熟悉後可全程使用鍵盤。

| 版本 | 功能 | 里程碑 | 可獨立交付的能力 |
| --- | --- | --- | --- |
| V1 專業文字與程式碼編輯器 | F1–F14 | M0–M12，含 M7A、M7B、M11A–M11G，共 22 階段 | 大檔、編輯、搜尋、輕量完成、Local History、Diff、工作區與 Git |
| V2 智慧型程式碼編輯器 | G1–G6 | M13–M18，共 6 階段 | 排序、Hex、Code Explorer、LSP 智慧提示、診斷與重構 |
| V3 輕量開發環境 | H1–H3 | M19–M21，共 3 階段 | 偵測本機工具鏈，執行 Build／Run／Test，從錯誤跳回原始碼 |

本文件是功能、順序與驗收正本。[CLAUDE.md](../CLAUDE.md) 與 [AGENTS.md](../AGENTS.md) 為逐字相同的執行指引。變更共同規則時同步核對三份文件。使用者已授權按順序自動完成所有里程碑，例行決策採推薦方案。一次只執行一個里程碑，每階段獨立開 PR，當前版本 CI 與獨立審查通過後合併，再進入下一階段。

**命名與原創性**　產品、視窗、About 及設定目錄用 Stratapad，macOS 封裝為 `Stratapad.app`。所有 package 以 `stratapad` 起頭，應用程式與執行檔名為 `stratapad`。自行設計與實作，禁止複製 PSPad 的程式碼、圖示或介面資產。PSPad 僅可用於事實性描述，不得放入產品名、標題、bundle ID 或套件名。商業發佈前由法務確認商標與授權。

**範圍外**　FTP／遠端檔案編輯、HTML 預覽、TiDy、拼字檢查、RTF／TeX 匯出、巨集錄製、外掛系統、協作編輯、AI 程式碼生成、平台 PR／MR、Issue 及 CI Dashboard 均不納入。標準 Git 遠端操作屬 F12。整合 Terminal 與完整 Debugger（DAP、斷點、Watch、Call Stack、Variables）留待評估，不列入 V3 驗收。

## 已確認決策 D01–D15

| 編號 | 決策 |
| --- | --- |
| D01 | Stratapad 自有原始碼採 MIT License 開源。Slint 桌面版採 Royalty-free，主選單「關於」保留 AboutSlint。第三方元件與資產各依原授權。 |
| D02 | M0 初始化本機 Git，建立基準版本與工作分支。儲存庫擁有者已將 GitHub 改為公開。自有程式碼以 MIT 公開，各階段分別開 PR 合併。未授權正式發行。 |
| D03 | 全專案各里程碑只以 Windows 11 驗收，可使用 Windows 虛擬機並註明環境限制。保留 macOS 支援與開發用途，不執行 macOS 驗證。 |
| D04 | 介面採繁體中文，保留必要的英文技術術語。 |
| D05 | 支援淺色、深色及跟隨系統。 |
| D06 | 只對能確保穩定的本機檔案使用 mmap。其餘採有界分段讀取。 |
| D07 | M0 即提供最小的 `cargo xtask gen-testdata`，CI 64MB、本機 1GB。 |
| D08 | Git 整合使用系統 Git CLI，沿用 SSH、Credential Helper 及受信任的 Git 設定。 |
| D09 | 各階段首次採用依賴時查證穩定相容版本，以 `Cargo.lock` 鎖定。 |
| D10 | 100MB 起進入大檔模式，超過 200MB 預設唯讀，可明確切換編輯。 |
| D11 | Local History 預設保留 30 天，每檔最多 50 版，單檔上限 10MB，總容量 1GB。 |
| D12 | Diff 首次顯示全部，差異前後各保留 3 行，可設為 0，記住上次設定。 |
| D13 | LSP 按需啟動。服務未安裝或不可用時，適用文件保留 F14 輕量提示。 |
| D14 | Windows 免安裝單一 `stratapad.exe`，macOS 單一 `Stratapad.app`，各自的發行大小目標 < 15 MB。Windows 版 M0 先量測，M12 驗收。 |
| D15 | Code Explorer 在原範圍之外也要支援 C、C++、React JSX／TSX。 |

## 開源合規規範 OSS01–OSS15

D01 決定授權方式，D02 涵蓋既有 GitHub 公開儲存庫。另建遠端、改變可見性與散布發行物須另獲授權。以下規範適用於各版本，依當階段實際使用或散布的內容驗收。

| 編號 | 要求 |
| --- | --- |
| OSS01 | Stratapad 自有原始碼採 [MIT License](https://opensource.org/license/mit)。公開前確認著作財產權與授權權限，含職務著作及外部貢獻。根目錄 `LICENSE` 收錄完整條文，散布複本或實質部分時保留著作權及授權聲明。 |
| OSS02 | 所有第三方直接與間接依賴均須能追溯來源、實際版本及授權條款。授權不明時先釐清再採用。 |
| OSS03 | 新增或升級套件前，核對選用功能、授權相容性及原始碼與二進位散布義務。未列入規格的依賴仍須先取得同意。 |
| OSS04 | 可參考通用功能與操作流程，自行設計與實作。禁止未經授權複製第三方商業軟體的程式碼、介面資源、範本或文案。 |
| OSS05 | 不直接使用其他產品的品牌圖示、Logo 或專有資產。採用原創或明確授權的素材，依條款署名，避免暗示官方關係。 |
| OSS06 | 語法定義、主題、字型、Snippets 逐項核對來源、使用與再散布權。優先呼叫系統字型，未取得散布權不得打包字型檔。 |
| OSS07 | 不直接存取 Visual Studio Marketplace，禁止載入或重新封裝僅授權 Visual Studio 系列使用的擴充套件。依 [Microsoft 使用限制](https://code.visualstudio.com/docs/supporting/faq#_can-i-use-a-microsoft-extension-outside-of-vs-code) 區分原始碼與發行成品。 |
| OSS08 | 每個 LSP 語言服務及其執行元件分別查核實際來源、版本、使用條件與再散布權，記錄是呼叫本機工具或隨附發行。 |
| OSS09 | 優先呼叫使用者已安裝的系統 Git CLI。若要隨附 Git，先另行核對授權、聲明與對應原始碼提供義務。 |
| OSS10 | 桌面版依 [Slint Royalty-free](https://www.slint.dev/legal/royalty-free/) 保留必要聲明，驗證使用者可從主選單開啟「關於」並看到 `AboutSlint`。不得將 Slint 本身改標 MIT。 |
| OSS11 | 禁止提交公司內部程式碼、真實 Log、帳密或機密資料。測試使用合成語料，提交前也要檢查範例、截圖與測試輸出。 |
| OSS12 | 正式發行前依實際散布內容產生第三方授權清單，列出元件與資產、來源、版本及授權，隨發行物附上必要條文與聲明。 |
| OSS13 | CI 加入依賴授權檢查，依鎖定版本及實際啟用功能檢查直接與間接依賴。授權缺漏或不相容須回報並處理，另人工核對非套件資產。開發期間，僅對六項已核准的間接依賴停維公告保留 CI 警告，依 docs/m0-spike.md 追蹤。新增停維公告須先審查。其他授權與安全檢查維持阻擋。 |
| OSS14 | 正式公開品牌前，在目標市場查核 Stratapad 名稱與圖樣的相同或近似商標、商品服務範圍及混淆風險，保留結果。 |
| OSS15 | 每次正式發行都重新核對授權與散布內容，逐一比對原始碼、Windows exe、macOS .app、隨附工具及第三方清單，記錄證據，未釐清的項目不得發行。 |

## 開檔前偵測與服務啟用

1. 開啟檔案或目錄前，先看路徑、大小、副檔名、特殊檔名、磁碟類型、有限內容樣本、BOM、EOL、超長行、二進位與 log 特徵。結合已知 Repository、輕量專案標記、信任狀態與偏好決定初始策略。初始偵測時間計入首屏。
2. 立即顯示可閱讀內容。首屏不等完整掃描、Git Status、語言服務或 SDK 查詢。無法快速確認時採安全、低成本預設。背景再確認編碼、索引、檔案增長、Repository 及專案資訊，不移動正在閱讀的內容。
3. 各分頁獨立決定，模式可組合。狀態列可查看模式、停用理由與可用調整。偏好依序為目前文件、工作區、全域、自動偵測、預設值，均受檔案安全及工作區信任限制。

| 情境 | 啟用 | 延後或關閉 |
| --- | --- | --- |
| 一般文字 | 基本編輯、搜尋、書籤，依大小保存歷史 | 自動括號、字詞完成與片段可選，無語言服務需求 |
| 大型 log | 優先閱讀與搜尋，提供跟隨檔尾，依 D10 唯讀 | 預設關閉上色、完成、片段、歷史備份、Blame、Code Explorer 與 LSP |
| 單一程式碼檔 | 依語言上色、F13、F14，依大小判斷歷史與符號分析 | Git 依目錄，LSP 依信任及需求，工具鏈依類型 |
| 程式碼工作區 | Explorer、必要的 Git 狀態，辨識專案 | 只啟動目前工作需要的語言服務，不自動執行建置 |
| 大型程式碼 | 可視範圍上色，縮排、括號、摺疊、片段按需，字詞索引有界 | 關閉全文分析、LSP、大型歷史備份與全檔 Blame |
| 二進位／網路 | 二進位預設唯讀，V2 可切換 Hex。網路檔採分段讀取 | 二進位不啟動文字分析及自動備份，網路檔減少額外 I/O |

- 非 Git 目錄的單一 log 不啟動 Git 子程序。專案內大型 log 只保留必要入口。History、Graph、Blame、Diff 各自按需載入。開兩個分頁不會自動比對。
- 自動偵測不授權初始化、安裝依賴或語言服務、執行腳本、Pull、Push、Build 或 Run。未知或不受信任的工作區先限制可能執行程式的設定、Hooks 與外部工具。未安裝工具仍可閱讀及編輯。
- **待量測的初值**為開頭抽樣最多 64KB、超長行 64KB／行、LSP 文件上限 5MB（依服務校正）。與 D10、D11、G3 的門檻分別判斷。驗證跨門檻、偵測失敗、同時開啟多種文件及關閉後釋放資源。

## 桌面 UI/UX 設計基準

已確認的第一版設計稿為 `Stratapad-Desktop-UX.pdf`（16 頁，1280 × 800），可編輯原稿為 `Stratapad-UX-20261220.pen`。依規格「設計稿頁次與驗收對照」逐階段核對，V1 對應第 01–12 頁、V2 第 13–15 頁、V3 第 16 頁。Pencil 僅供設計，產品使用 Rust + Slint 桌面 GUI。畫面尺寸、示例資料與替代字型僅供參考，實際視窗需支援縮放與平台字型。

- 以文件為主。常用操作可從具名按鈕或選單找到，進階選項預設收合。無 Session 顯示開始畫面，有 Session 依偏好還原。單開大型 log 保留閱讀、搜尋與跟隨檔尾，開專案才展開檔案總管，進入比對才顯示比對工具列。
- 沿用 Windows 視窗選單與 Ctrl 快捷鍵、macOS 系統選單與 Command 快捷鍵。使用中性底色、深淺主題與藍綠色選取提示，狀態同時用文字或符號表達。Diff 以綠色 +、紅色 −、琥珀色 ~ 區分增刪改，另標出行內差異。
- 分頁、可收合側欄與底部面板保留文件焦點和位置。狀態列可查模式與停用原因。清楚區分未存、未暫存、已暫存、Git 歷史與本機歷史。還原或捨棄前說明影響、保護方式與回復限制。

### 設計稿頁次與驗收對照

下表記錄核准的操作流程。設計檔保留在專案外，PDF 的 SHA-256 為 `490beedf5c640d4760f2de57ef52de703fda516013b1508ca63c0aa7ea5f606e`。同一頁可能呈現多階段成果，只驗收當期已納入的功能。畫面未展示的功能、例外處理與效能要求仍依各節規格。

| 頁次 | 畫面 | 功能與里程碑 | 操作及預期結果 |
| --- | --- | --- | --- |
| 01 | 開始 | F3、F4、F11／M4、M10、M11A、M12 | 無 Session 時可開檔、開資料夾、新增文件、比對檔案，支援拖放與最近開啟。 |
| 02 | 大型 log | F1、F6、F8／M2、M4、M5 | 開檔即讀，顯示唯讀、大小、索引進度與取消。搜尋高亮、跳上下筆、列出全部、切換書籤及跟隨檔尾均可直接找到。 |
| 03 | 程式碼編輯 | F5、F10、F11、F13、F14／M3、M7–M9（含 M7A、M7B）、M11A–M11B | 從目錄樹開檔，分頁與行號旁標示未存修改。提示列出來源與接受、關閉按鍵，無 SDK 也可使用。 |
| 04 | 工作區搜尋 | F7、F11／M6、M11A | 明示搜尋磁碟檔案，提供檔名、子目錄及忽略規則。結果依檔案分組，點選定位，可匯出結果。 |
| 05 | 顯示全部 | F4／M10、M11 | 首次並排顯示並定位首處，標明兩側來源、行內字元、增刪改統計及差異概覽。可同步捲動、跳轉或改用行內檢視。 |
| 06 | 僅顯示差異 | F4／M10、M11 | 工具列直接切換。依 D12 同步收合相同行，標示隱藏行數，可局部展開、再收合。保留原行號、目前差異與統計。 |
| 07 | Git 變更與提交 | F10、F12／M11B、M11D–M11F | 明示分支、同步方向、暫存及未追蹤狀態。從比對選行或區段暫存，提交按鈕標明範圍，捨棄另行確認。 |
| 08 | 提交圖與檔案歷史 | F3、F12／M11C–M11D | 搜尋或篩選提交，選取後查看變更檔並與上一版比對。時間軸標明 Git 與本機版本來源。 |
| 09 | 還原本機歷史 | F3、F4／M4、M10–M11 | 比對舊版與目前版本，可另存。還原前列出檔名、時間和覆寫範圍，保護未存修改，備份失敗即停止還原。 |
| 10 | 三方合併 | F12／M11G | 對照目前、共同基礎與傳入版本，結果可編輯。顯示剩餘衝突與中止入口，明確解決後才暫存，提交需另行操作。 |
| 11 | 資料與隱私 | F3、D11、D14／M4、M12 | 依「Windows 免安裝與資料位置」核對帳戶資料、排除規則與清除範圍。 |
| 12 | 快捷鍵 | UX05、UX06、UX16、UX18／M0、M12 | M0 先驗平台按鍵。M12 可搜尋、修改與重設，衝突時顯示既有命令，允許重新輸入或取消。 |
| 13 | 排序與去重 | G1／M13 | 選欄位、型別、順序與去重方式，預覽前後差異及行數，結果開新分頁，保留原檔。 |
| 14 | Hex | G2／M14 | 唯讀顯示位址、每列 16 bytes 與文字。搜尋同步標示兩欄，可跳位址、換編碼及切回原位置。 |
| 15 | 程式碼結構與智慧提示 | G3–G5／M15–M17 | 深色 React TSX 畫面連動符號與游標。提示標示語言服務及型別，服務不可用時依 D13 降級。 |
| 16 | 建置與問題定位 | H1–H3／M19–M21 | 顯示信任狀態、目標、組態、工作目錄及命令，明確啟動建置、執行或測試。從問題清單跳回錯誤行欄，可查看輸出及重跑。 |

## Windows 免安裝與資料位置

- 交付單一 `stratapad.exe`。在允許執行的 Windows 11 上，標準使用者雙擊即可開檔，無須安裝精靈、系統管理員權限、首次設定或額外安裝執行環境。基本編輯、搜尋及兩檔比對可離線使用。Git、LSP、SDK 與工具鏈按需使用本機工具，缺少時僅限制相依功能，不自動安裝。
- 透過 `directories` 取得目前使用者的 Stratapad 設定與資料目錄，保存偏好、快捷鍵、最近開啟清單、Session、書籤及符合 D11 的 Local History。這些資料不隨 EXE 移動，不寫到 EXE 旁或專案目錄，不另設隨身模式。原始文件與 Git 儲存庫留在原處。F2 安全存檔仍在目標檔同目錄建立暫存檔。
- 「設定 → 資料與隱私」可開啟資料目錄、設定啟動還原與舊版保留、管理排除清單及清除最近開啟清單。提示歷史可能含原始碼或文件內容。清除清單不刪原檔或歷史，移除 EXE 也不清除帳戶資料。資料目錄不可寫時說明受影響項目，保留基本閱讀與編輯能力，不改寫到 EXE 旁。

## 介面與操作

無 Session 時提供「開啟檔案、開啟資料夾、新增文件、比對檔案」、拖放區與最近開啟。已有 Session 優先還原。一般文件以編輯區為主，專案開啟 Explorer，進入 Diff 才顯示比對工具列。依版本及情境顯示可用命令。

| 區域 | 第一次使用即可找到的操作 |
| --- | --- |
| 選單、分頁 | 檔案、編輯、選取、檢視、搜尋、比對、Git、執行、工具、視窗及說明。分頁顯示未存狀態 |
| 左側工具列、可調整側欄 | 檔案總管、搜尋、Git、書籤、歷史、Code Explorer。檔案右鍵可看歷史、比對或在系統顯示 |
| 編輯區 | 行號旁切換書籤，選取文字後搜尋自動帶入。提示清單可用鍵盤操作 |
| 可收合底部面板 | 搜尋結果、Git History、Problems、Output、Test Results。點項目定位 |
| 狀態列 | 點擊分支、行號、編碼、EOL、唯讀及文件模式即可操作。另顯示行欄、大小與背景進度 |

常用命令直接呈現，Regex、Diff 前後文、Rebase、Reset、建置目標等收在具名選項。用文字、符號與色彩區分狀態。圖示一致，避免持續動畫，一般文字對比以 4.5:1 為設計目標。

### 平台快捷鍵

以下為初始配置，實作時核對平台保留鍵及 IME。選單與 Tooltip 顯示快捷鍵，可搜尋、自訂、檢查衝突及重設。依焦點派送，組字期間不攔截候選操作。

| 操作 | Windows | macOS |
| --- | --- | --- |
| 新增／開啟／儲存／關閉分頁 | Ctrl+N／O／S／W | ⌘N／O／S／W |
| 另存新檔、結束程式 | Ctrl+Shift+S、Alt+F4 | ⌘⇧S、⌘Q |
| 復原、重做 | Ctrl+Z、Ctrl+Y | ⌘Z、⌘⇧Z |
| 剪下／複製／貼上／全選 | Ctrl+X／C／V／A | ⌘X／C／V／A |
| 搜尋、下一筆、上一筆 | Ctrl+F、F3、Shift+F3 | ⌘F、⌘G、⌘⇧G |
| 行首／尾、文件開頭／結尾 | Home／End、Ctrl+Home／End | ⌘←／→、⌘↑／↓ |
| 單字移動、刪除前一字詞 | Ctrl+←／→、Ctrl+Backspace | ⌥←／→、⌥Delete |
| 矩形選取、切換註解 | Alt+拖曳、Ctrl+/ | Option+拖曳、⌘/ |
| 關閉目前操作面板 | Esc | Esc |

## 效能目標

下表是設計目標，實測另見 [量測紀錄](bench.md)。里程碑 M1 完成後用基準測試校正。以 release build 在 Windows 11（NVMe SSD、16GB RAM）上驗收。虛擬機須註明客體架構、顯示與儲存環境，數據僅代表受測環境。「記憶體」指程式自己的 private bytes，不含 mmap 映射進來、屬於系統檔案快取的頁面。

| 項目 | 情境 | 目標 |
| --- | --- | --- |
| 啟動 | 冷啟動到空白視窗 | < 200 ms |
| 開檔首屏 | 1GB UTF-8 文字檔，顯示第一頁並可捲動 | < 300 ms |
| 行索引完成 | 1GB、約 1,600 萬行，檔案已在系統快取 | < 2 s（冷快取 < 4 s），期間 UI 不卡 |
| 跳行 | 索引完成後跳到任意行號 | < 50 ms |
| 捲動程式處理 | 拖曳捲軸或連續滾輪 | 每幀程式處理時間 < 16 ms |
| UI 執行緒 | 捲動請求、套用結果等單次工作 | 預算約 2 ms，分項記錄超支 |
| 捲動顯示流暢度 | 依視窗所在螢幕的更新率驗證 | 追蹤漏幀、長延遲及實際操作，與程式處理分開判讀 |
| 輸入延遲 | 在 1GB 檔任意位置打字 | < 16 ms |
| 閒置 CPU | 無輸入、無背景工作 10 秒後 | < 0.5% |
| 記憶體 | 開一個 1GB 檔、索引完成 | < 80 MB |
| 單檔搜尋 | 1GB 檔純文字搜尋，全部結果 | < 1.5 s |
| 兩檔比對 | 兩個 100MB 檔 | < 3 s |
| 兩檔比對 | 兩個 1GB 檔 | < 30 s，額外峰值記憶體 < 600 MB，完成後釋放 |
| 存檔 | 1GB 檔有少量修改 | < 5 s，寫暫存檔再取代原檔 |
| 發行大小 | Windows 免安裝單一 `stratapad.exe`，量測 release 成品 | < 15 MB |

| 補充驗收 | 目標 |
| --- | --- |
| M5 搜尋 50 萬筆結果 | 額外私有記憶體 < 50 MB |
| M6 固定 1 萬檔案目錄 | 首筆結果 < 1 s |
| M7 跳至 1GB 程式碼中間 | 首屏上色 < 100 ms |
| M13 大檔排序 | 私有記憶體峰值 < 256 MB |

**新增量測目標，待固定環境校正**　一般專案 Explorer 首次顯示及 Local History 清單各 < 300 ms。Git Status 首批結果與 Git History 前 100 筆各 < 1 s。已載入的 Diff 切換模式及取消操作回饋各 < 100 ms。一般分頁切換與 F14 提示各 < 50 ms。已就緒的 LSP 完成提示 < 150 ms。記錄服務冷啟動與遠端延遲，分開報告。

分別量測單檔、編輯及 Undo、完成快取、搜尋、Diff 暫時峰值與回落、Git 分頁、歷史磁碟容量、排序及多功能混合情境。LSP 與 Build 另列主程式、各子程序及合計成本。未使用的語言服務不啟動，閒置時不持續查 Git。

### 捲動效能驗收（方案 A）

1. 每個有效畫面分別加總請求準備、背景讀取與資料處理、UI 套用及繪製回呼耗時。逐幀檢查 < 16 ms。另列執行緒喚醒、佇列、等待重繪及相鄰畫面的完整間隔，保留過去間隔 ≥ 16 ms 的統計供對照。不得扣除已在工作區段內發生的停頓。
2. UI 執行緒各次工作另對照約 2 ms 預算，列出超支次數、最慢值及所在階段。繪製亦單列。不可用背景讀取平均值或整幀平均值代替。
3. 記錄更新率、縮放、操作方式與取樣位置。以 1,000 / Hz 毫秒為一個更新週期，60 Hz 約 16.67 ms，120 Hz 約 8.33 ms。分別報告長間隔、漏幀及其比例與最壞情況，註明估算方法。只有繪製回呼時只能估計，不能據此宣稱硬體漏幀或實際呈現通過。更新率未知或變動時列明限制。沒有核准的容許比例前，呈現結果交由使用者確認。

## V1 專業文字與程式碼編輯器

### F1 開檔與大檔核心

- [ ] 開 1GB UTF-8 檔符合效能目標表的「開檔首屏」「行索引完成」「記憶體」三項
- [ ] 索引建立中可以捲動與閱讀，狀態列顯示進度，總行數在完成後補上
- [ ] 自動偵測編碼。有 BOM 的 UTF-8 / UTF-16 LE / UTF-16 BE 直接採用。無 BOM 時判斷 UTF-8，否則用偵測器猜 Big5 等舊編碼
- [ ] 狀態列顯示目前編碼，可手動「以其他編碼重新開啟」
- [ ] 換行符號 CRLF、LF、CR 都能正確分行，狀態列顯示主要格式。存檔維持原格式
- [ ] 中文全形字以顯示寬度 2 計算欄位，游標欄號與欄區塊選取不會錯位
- [ ] 檔案被外部程式修改時提示重新載入。log 檔可選「自動跟隨檔尾」
- [ ] 含 NUL 等二進位內容的檔案可以開，不當機，以符號顯示控制字元
- [ ] 每個分頁依「開檔前偵測與服務啟用」判斷功能。驗證 D10 的 100MB、200MB 及其兩側，手動切換不遺失內容。

### F2 編輯與存檔

- [ ] 支援輸入、刪除、剪下、複製、貼上、復原 / 重做（不限步數，記憶體以 piece 計）
- [ ] 在 1GB 檔中間插入、刪除，輸入延遲符合目標
- [ ] 存檔先寫暫存檔再取代原檔，中途失敗原檔不受影響
- [ ] 依 D10 預設保護大檔，提供唯讀與可編輯切換，避免誤改
- [ ] 中文 IME、字素移動及連續輸入群組正確。重做、全部取代和多位置編輯維持一致的復原單位。
- [ ] 原編碼、BOM、混合 EOL 及未修改區域的原始 bytes 保持不變。不可表示的新字元阻止有損寫回，提供改編碼或另存新檔。
- [ ] 取代前檢查外部修改。權限不足、檔案占用或磁碟空間不足時保留原檔與未存修改，說明重試及另存選項。

### F3 多分頁、Session 與 Local History

- [ ] 多分頁開檔，分頁顯示檔名與未存檔標記，可拖曳排序
- [ ] 關閉程式再開，回到上次開的檔案、各分頁的捲動位置與游標
- [ ] 未存檔的修改在關閉時提示。不自動把未存內容寫回原檔
- [ ] 區分同名檔案，支援關閉目前、其他、全部與重新開啟最近分頁。個別文件失效不阻斷其餘還原。M11A 加入工作區及面板狀態。
- [ ] M4 在符合 D11 的文件儲存前保留舊版至本機資料目錄，可查看、另存、還原，還原前保護目前內容。M10 接入可視化比對。
- [ ] 即使在 Git 內也適用。可排除檔案與目錄，預設排除敏感內容、二進位與超限文件。唯讀時不寫歷史，超限或備份失敗要提示，依期限、版數及總量清理。Local History 不保證當機復原。

### F4 兩檔比對

- [ ] 選兩個檔（或兩個分頁）開比對檢視，左右並排、同步捲動
- [ ] 新增、刪除、修改的行用不同底色。修改行再標出行內不同的字元
- [ ] 「上一處 / 下一處差異」快捷鍵，狀態列顯示「第 n / 共 m 處」
- [ ] 可選擇忽略行首尾空白、忽略全部空白、忽略大小寫
- [ ] 比對在背景執行，顯示進度、可取消。比對中 UI 可操作
- [ ] 比對結果的概覽條（縮小地圖）標出差異位置，點擊跳轉
- [ ] 兩個 100MB 與兩個 1GB 檔符合效能目標
- [ ] 進入比對即自動標示全部差異，預設定位首處。新增／刪除用 +／− 輔助，修改行標出字素差異。缺行以虛擬空白對齊。顯示增刪改行數與區段數，相同時直接提示。
- [ ] 工具列直接切換「顯示全部／僅顯示差異」（參考 Visual Studio 2022）與左右並排／Inline Diff。依 D12 同步收合、局部展開及再收合，保留原始行號、目前差異與統計。切換顯示不重算完整 Diff 或重跑 Git。
- [ ] 除檔案與分頁外，支援未存內容對磁碟、Local History 對目前或另一歷史版本，M11D 加入 F12 來源。來源變更時標示結果過期並提供重新比對。

### F5 程式碼閱讀

- [ ] 行號、目前行高亮、自動換行開關
- [ ] 依副檔名及內容辨識下列 15 種語言／模式，可手動切換。
- [ ] 上色只處理可視範圍附近，在 1GB 檔中跳到任意位置不會因上色卡住
- [ ] 游標在括號旁時高亮配對括號，快捷鍵跳到配對位置
- [ ] 依縮排摺疊，支援巢狀與編輯後更新。搜尋及比對使用完整內容，跳至書籤與搜尋結果時展開必要範圍
- [ ] 顯示空白與定位字元的開關

| 語言 | 副檔名與驗收情境 |
| --- | --- |
| C、C++ | `.c .h .cpp .cc .cxx .hpp .hxx`，前置處理器、巨集、模板、指標及多行註解 |
| C#、Rust、Python、SQL | `.cs .rs .py .sql`，跨行註解、字串及括號（依語言適用性） |
| JavaScript、TypeScript | `.js .mjs .cjs .ts`，樣板字串及型別 |
| React JSX、React TSX、Vue | `.jsx .tsx .vue`，標籤、屬性、巢狀元件、運算式、Hooks、型別與混合語法 |
| JSON、XML、YAML、Markdown | `.json .xml .yaml .yml .md .markdown`，巢狀資料、標記與程式碼區塊 |

### F6 單檔搜尋與取代

- [ ] 搜尋支援大小寫、整字、regex。即時標出可視範圍內所有符合
- [ ] 選擇「列出全部」後，結果面板逐行顯示行號、該行內容並高亮關鍵字，點擊跳轉
- [ ] 結果邊找邊顯示、可取消，面板只存位置，1GB 檔數十萬筆結果不爆記憶體
- [ ] 取代與全部取代，全部取代可一次復原
- [ ] 結果可匯出成文字檔
- [ ] 搜尋目前 Buffer，含未存與跨 Piece 內容，提供上／下一筆與總數。驗證零長度 Regex、取消與搜尋期間編輯。

### F7 多檔搜尋

- [ ] 指定資料夾、檔名篩選（如 `*.cs;*.log`）、是否含子資料夾、是否遵循 .gitignore
- [ ] 自動略過二進位檔，大小上限可設
- [ ] 結果依檔案分組，顯示符合數、行號與高亮的行內容，點擊開檔並跳到該行
- [ ] 多執行緒搜尋，邊找邊顯示，可取消
- [ ] M11A 可指定目前工作區。清楚標明磁碟搜尋範圍，部分檔案無權限、消失或讀取失敗時顯示原因並保留其餘結果。

### F8 書籤

- [ ] 切換書籤、上一個 / 下一個書籤、清除全部
- [ ] 書籤清單面板，顯示行號與行內容
- [ ] 書籤隨 session 保存。檔案內容在書籤之前插入或刪除行時，書籤跟著移動

### F9 欄區塊與多游標

- [ ] Alt（Mac 為 Option）+ 拖曳或 Alt + Shift + 方向鍵做矩形選取
- [ ] 矩形區塊可複製、刪除、貼上、多行同時輸入
- [ ] 含全形中文與 Tab 的行，選取邊界仍以顯示欄對齊
- [ ] 新增多個游標、選下一個或所有相同文字、在多行行首／尾加入游標。同步輸入、刪除、貼上，一次 Undo 還原整組。測短行、空行、重疊、Emoji 與組合字元。

### F10 修改行標示

- [ ] 行號旁標出本次開檔後修改過、尚未存檔的行
- [ ] 存檔後標示改為「已存」顏色或清除
- [ ] M11B 清楚區分未存（Buffer 對磁碟）、Git Changes（Working Tree 對 Index）及 Staged Changes（Index 對 HEAD）。儲存與提交獨立，Undo／Redo 更新標示。

### F11 Explorer 與工作區

- [ ] 開啟、拖放及記住最近資料夾。目錄樹延遲載入，支援展開、收合、重新整理、快速尋找及外部變更監看。
- [ ] 新增檔案或目錄，重新命名同步更新分頁，刪除優先使用系統垃圾桶。保護未存內容，支援複製完整／相對路徑、在 Explorer／Finder 顯示。
- [ ] 恢復目錄展開狀態、分頁、面板與閱讀位置。提供工作區搜尋及信任提示。M11B 起在檔案總管顯示 Git 狀態並切換 Repository。

### F12 Git 版本控制

以 VS Code 內建 Git 工作流程為功能基準，依 D08 使用系統 Git。左側 Source Control 優先顯示目前分支、變更、暫存、提交訊息及同步入口。進階操作收在具名選單。

- [ ] **Repository**　自動辨識一般資料夾、子目錄、尚無 Commit 的 Repository、多個及巢狀 Repository、Worktree 與 Submodule。支援明確操作 Initialize、Clone（HTTPS／SSH）、開啟、切換、Worktree 建立／移除及 Submodule 初始化／更新。缺少 Git 時其餘編輯功能可用。
- [ ] **狀態與提交**　區分 Changes、Staged、Untracked、Conflict。可加入 `.gitignore`，Stage／Unstage 單檔、全部、區段或選取行，捨棄檔案或指定修改。提供 Commit、Commit All、Amend、Undo Last Commit（保留修改）、Commit & Push、Commit & Sync 及 Hooks 失敗回饋。
- [ ] **History／Graph**　分批載入 Commit 圖，顯示父子及 Merge 關係、HEAD、分支、Tag、作者、日期、訊息、Hash、進出方向。可搜尋訊息／Hash、按分支／作者／日期／路徑篩選、複製 Hash、查看變更檔案與統計。
- [ ] **Timeline／Blame**　檔案歷史追蹤重新命名。時間軸明確區分 Git Commit 與 Local History，可開啟歷史唯讀版、比對、另存與確認後還原。按需查目前行或切換逐行 Blame，可視範圍快取，懸停看作者／時間／訊息，點擊開啟 Commit 與 Diff。
- [ ] **Git Diff**　點擊變更或歷史檔即進入 F4。涵蓋 Working Tree ↔ Index、Index ↔ HEAD、Working Tree ↔ HEAD、Commit ↔ Parent／Commit／Branch／Tag／Remote／Merge Base、Branch ↔ Branch／Merge Base、Local ↔ Remote、Stash ↔ Working Tree。辨識新增、刪除、重新命名、二進位。從可寫的適用檢視操作 Stage、Unstage 或 Discard，確認來源仍有效。忽略空白等顯示設定不能改變實際暫存內容。
- [ ] **Branch／Tag**　顯示 upstream，從指定 Commit 建立分支、切換、重新命名、刪除、Publish、Checkout 遠端分支或指定 Commit，提示 Detached HEAD。支援 Tag 建立、檢視、刪除及推送。
- [ ] **Remote**　管理遠端、Fetch、Fetch All、Pull、Pull with Rebase、Push、Sync（先拉取再推送）、Prune、Ahead／Behind。Auto Fetch 預設關閉。顯示目標分支與 Git Output，遮蔽敏感資料。
- [ ] **Stash／復原**　支援 Stash、Include Untracked、Staged、檢視、比對、Apply、Pop、Drop、Revert、Reset Soft／Mixed／Hard。分清取消暫存與捨棄內容。
- [ ] **三方合併**　Merge、Rebase、Cherry-pick 支援 Continue／Abort。自動提示衝突，說明 Current、Incoming、Base 和 Result 對應版本。可採用任一側或兩者、手動修改、上下定位、顯示剩餘數量、完成後 Stage。未解決衝突不得自動提交。

切換分支及改寫工作目錄前保護未存分頁。Discard、Reset、刪除分支／Stash 等先預覽範圍、警告不可回復部分並提供可行的保存方式。歷史改寫前記錄可回復的 Commit，已發佈的修改優先 Revert。Reflog 無法保證找回未提交內容。禁止自動 Force Push，保護 main／master。操作失敗或中止後重讀實際狀態。憑證交由系統管理，不在應用程式設定或紀錄保存密碼或 Token。

### F13 程式碼撰寫輔助

- [ ] M7A 依語言、註解與字串情境補齊圓／方／大括號、單雙引號及反引號。游標置中、略過既有右字元、成對刪除空組、包覆選取範圍。IME 組字時暫停。
- [ ] 延續及偵測縮排寬度、Tab／Spaces。支援大括號、Python 冒號、XML／JSX／Vue 標籤、貼上縮排與 Tab／Shift+Tab 區塊操作。
- [ ] 切換適用的行、區塊及多行註解，依 JSX／Vue 所在區段選用語法。
- [ ] 複製、刪除、上下移動、合併行及上／下插入行。清除行尾空白、轉換 Tab／Spaces、大小寫、選取目前字詞及高亮相同字詞。
- [ ] M9 與 F9 共用多游標編輯。測 Unicode、混合 EOL、復原與輸入延遲。

### F14 輕量自動完成與 Snippets

- [ ] M7B 不依賴 SDK 或語言服務。依前綴與相關性排列目前文件識別字、最近字詞、關鍵字與 Snippets，可選納入相關小型已開啟文件。大型文件只用有界索引，清楚區分字詞與語意來源。
- [ ] 自動或手動觸發，可調整觸發方式。上下選取、Tab／Enter 接受、Esc 關閉。中文組字時不干擾，過期建議不可套用。
- [ ] 片段依語言分類，可自訂，Tab 依序填寫。涵蓋 C# 類別／屬性／迴圈／例外／using、C／C++ main／include／迴圈／struct／switch、Rust fn／impl／struct／match／enum、JS 函式／箭頭／async、TS interface／type／class。
- [ ] 另含 React 函式元件與 Hooks、Vue template／script setup／computed、Python def／class／try、SQL SELECT／INSERT／UPDATE／JOIN、XML 成對標籤、Markdown 標題／表格／程式碼區塊。

## V2 智慧型程式碼編輯器

沿用 V1 文件核心及開檔策略。

### G1 依欄排序並移除重複行

- [ ] 依整行或指定欄排序，欄可用分隔符號（逗號、Tab、自訂）或固定字元位置指定
- [ ] 遞增 / 遞減、文字 / 數值、是否忽略大小寫
- [ ] 移除重複行，只保留第一筆，或只列出重複行
- [ ] 小於 64MB 在記憶體中排序行位置與鍵，內容仍由 FileSource 讀取。64MB 起或超出記憶體預算時改外部排序（切塊排序後多路合併，暫存檔放系統 temp），程式私有記憶體峰值 < 256 MB
- [ ] 結果開成新分頁，不直接覆寫原檔。可取消、有進度

### G2 Hex 檢視

- [ ] 位址、16 進位、文字三欄，每行 16 bytes。可切換文字欄的編碼
- [ ] 依 D06 只讀取可視範圍，1GB 檔捲動流暢、記憶體不隨檔案大小成長
- [ ] 跳到指定位址。與文字檢視切換時對應到同一個位置
- [ ] 第二版只做檢視與搜尋 hex 字串，不做 hex 編輯

### G3 Code Explorer

- [ ] 側邊面板列出目前檔案的函式、類別、方法、區段（Markdown 標題）
- [ ] 點擊跳到定義位置。面板跟隨游標高亮目前所在的符號
- [ ] 至少支援 C#、Rust、TypeScript / JavaScript、Python、Markdown、C、C++、React JSX／TSX（D15）
- [ ] 只在檔案小於設定上限（預設 20MB）時解析，大檔顯示「檔案過大，不分析」
- [ ] 解析在背景執行，編輯後延遲重新解析，不影響輸入延遲
- [ ] 優先用 syntect scope，準確度不足才評估 tree-sitter。M16 後依服務能力使用 Document Symbols。

### G4 LSP 語言服務整合

- [ ] 偵測已安裝服務與能力，適用文件在受信任情境按需啟動，同一工作區適當共用。支援文件增量同步、取消、逾時、異常重啟、文件關閉及工作區程序回收。失敗時依 D13 降級。
- [ ] 候選包含 C# Roslyn 系、Rust rust-analyzer、C／C++ clangd、JS／TS／React TypeScript Language Server、Vue Language Server、Python Pyright。SQL 待選。M16 逐項核對版本、授權、散布、安裝及 Windows 能力，記錄實際支援表。

### G5 智慧提示與導覽

- [ ] M17 依型別提示成員、方法、屬性與欄位，提供 Signature Help、多載、Hover、Auto Import。
- [ ] 依服務能力提供 Go to Definition／Implementation、Find All References、Document Symbols 及跨文件導覽。驗證中文、Emoji、未存內容及過期回應。

### G6 即時診斷、格式化與重構

- [ ] M18 即時語法與語意診斷，Problems 面板依 Error／Warning／Information 分類並定位。支援 Quick Fix、Code Actions、Rename Symbol、Format Document／Selection、可選 Format on Save。
- [ ] 多文件變更預覽範圍，套用前核對每份文件版本並保留回復方式。過期則先停止套用並重新計算，部分失敗清楚列出影響。格式化可一次 Undo。

## V3 輕量開發環境

### H1 專案與工具鏈偵測

- [ ] M19 支援多專案、SDK／Runtime／Compiler 檢查、組態與目標選擇、缺少工具提示及工作區信任。Debug／Release 指建置組態。
- [ ] `.sln`／`.csproj` 對應 .NET Build／Run／Test，`Cargo.toml` 對應 Rust Build／Run／Test／Check，`package.json` 列出 Node.js／React／Vue Scripts。
- [ ] `CMakeLists.txt` 提供 C／C++ Configure／Build，`Makefile` 列出目標，`pyproject.toml` 提供 Python Run／Test，`.py` 提供 Run。僅偵測時不執行專案內容。

### H2 Build／Run／Test

- [ ] M20 依可用工具提供 Build、Rebuild、Clean、Run、Stop、Test。執行前顯示目標、組態、工作目錄與遮蔽敏感值後的命令及參數。
- [ ] 僅使用本機已安裝且允許的工具。由使用者明確啟動，背景執行並管理子程序。驗證成功、失敗、停止和程序清理，不承諾停止能撤銷既有副作用。

### H3 Build Output 與 Problems

- [ ] M21 串流顯示輸出，彙整成功／失敗、耗時、錯誤、警告與測試結果。支援分類、篩選、點擊檔案行欄定位、取消及重跑。
- [ ] 限制大量輸出與暫存資源，驗證多專案、含空白及 Unicode 路徑、未能解析的訊息與敏感資料遮蔽。

## 架構與模組切分

app 負責視窗、輸入、命令、Explorer、各檢視與平台整合。app 可呼叫服務與 core，服務向下使用 core。所有 library 均不得依賴 app 或 Slint。只在對應里程碑有需要時建立模組。

| 路徑 | Package | 責任 |
| --- | --- | --- |
| crates/app | stratapad | Slint UI、狀態與操作派送 |
| crates/core | stratapad-core | FileSource → 稀疏 LineIndex → PieceTable，共用 Buffer、編碼、位置換算、多位置編輯、Undo／Redo、安全存檔 |
| crates/search | stratapad-search | 單檔、多檔、Hex 搜尋，只回傳位置 |
| crates/diff | stratapad-diff | 行 hash、Histogram、字素差異、對齊與差異區段 |
| crates/syntax | stratapad-syntax | 可視上色、語言規則、摺疊、括號、輕量完成、Snippets、符號 |
| crates/session | stratapad-session | 設定、Session、書籤、Local History |
| crates/git | stratapad-git | M11B 起整合系統 Git CLI、Repository 與歷史版本 |
| crates/language | stratapad-language | M16 起負責 LSP 與服務生命週期 |
| crates/tools | stratapad-tools | V3 視實際需要建立，管理工具鏈與執行 |
| xtask | stratapad-xtask | 測試資料及效能工具 |

### 文件與執行緒

- 所有文字功能讀取同一份文件對應的 Buffer。區分未存文件、磁碟、Index 和 Commit。測試以外禁止對使用者文件使用 `fs::read`／`read_to_string` 或整份載入記憶體。Git 大型版本串流至受控暫存檔，透過 FileSource + LineIndex 存取。
- **LineIndex**　每 1,000 行存一個 byte offset（`Vec<u64>`），1GB 檔約 1.6 萬筆、百 KB 級。找第 n 行時先跳到最近的檢查點，再用 memchr 往後掃最多 999 個換行。分段建索引須處理跨段 CRLF、多位元組及超長行，限制每次工作量。
- **PieceTable**　原檔片段指向 FileSource，新增文字放在 append buffer。每個 piece 記錄自己的換行數，編輯後仍可快速由行號找位置。自行實作行索引與 Piece Table，不以全文載入的 rope 取代。
- 共用 byte offset、邏輯行、grapheme、顯示欄與視覺列換算，涵蓋 Tab、換行、摺疊、Diff。LSP 另依協議協商位置編碼，驗證跨文件往返。
- UI 執行緒單次工作預算約 2 ms。只渲染、上色和計算可視範圍及小幅邊界的行內差異。語法狀態有限回溯並快取，逾時先顯示純文字。只在輸入或背景結果到達時重繪，不持續更新。
- 索引、搜尋、行比對、存檔、Session 與歷史寫入、目錄、Git、排序、符號、語言服務、工具鏈皆在背景作業。以有界佇列、channel、取消旗標及適用的逾時控制，回報進度、文件 ID 和版本，丟棄過期結果。具副作用的操作僅在安全點中止。關閉時回收工作、暫存檔、快取與子程序。

### 跨平台與資料安全

- `#[cfg(target_os)]` 只允許在 `core::file_source` 與 `crates/app/src/platform/`。mmap 相關 unsafe 僅限前者，必須附 SAFETY 註解說明穩定條件。macOS 每次讀前檢查長度，縮小時棄用舊映射並安全重開。檢查後仍可能截斷並觸發 SIGBUS，長度檢查不能單獨保證安全。依 D06 處理持續寫入、Tail Follow、輪替、SMB 及穩定性不明的檔案。
- 所有路徑使用 Path／PathBuf。處理 Windows 磁碟代號、UNC、超過 260 字元的路徑與 macOS NFD 檔名，比對與篩選時正規化，保留原路徑。用 notify 監看，跟隨檔尾時額外檢查檔案大小以補強延遲或合併的事件。
- 新檔預設 Windows CRLF、Mac LF，可設定。舊檔遵循 F2，同目錄暫存檔成功寫完才取代。設定與 Session 透過 directories 取得各平台的 Stratapad 目錄。
- Windows 用 Consolas 搭配微軟正黑體，Mac 用 Menlo 搭配蘋方。用邏輯像素及正確縮放換算。欄寬用 unicode-width，游標按 unicode-segmentation 的字素移動。自繪編輯區在游標位置用隱藏 Slint TextInput 接收組字、確定與取消，僅將確定文字送入編輯。評估 FocusScope 原生 IME 前先驗證實際版本與 Windows 行為。
- M12 依 D14 產出 Windows 免安裝單一 `stratapad.exe` 及 macOS Apple Silicon／Intel Universal `Stratapad.app`。執行時不依賴旁置的 DLL、字型或資源包。依 OSS10、OSS12 保留關於畫面與必要授權聲明。確認公司 Windows 執行政策，若遭封鎖則記錄限制。Mac 對外提供前安排簽章及公證，另確認帳號與授權。

### 依賴與慣例

採 D09，不將舊版號當作可用性證明。新增未列出的依賴前先說明用途與取捨並取得同意。候選語言服務、tree-sitter 與備援 GUI 不代表已批准安裝。

| 領域 | 選擇 |
| --- | --- |
| GUI、映射、索引 | slint、memmap2、memchr、rayon |
| 編碼與文字 | encoding_rs、chardetng、unicode-width、unicode-segmentation |
| 搜尋、比對、上色 | grep-searcher、grep-regex、ignore、imara-diff Histogram、syntect（default-fancy） |
| 檔案與設定 | notify、tempfile、serde、serde_json、directories |
| 錯誤、紀錄、測試 | library 用 thiserror，anyhow 限 app 與 xtask。用 tracing，app 以 tracing-subscriber（僅 fmt）處理一般診斷，library 禁用 println!。隨機測試用 proptest |

程式註解與 commit 訊息用英文，文件可用繁體中文。參考 [Slint 授權](https://www.slint.dev/legal/royalty-free/)、[字型](https://docs.slint.dev/latest/docs/slint/guide/development/fonts/)、[FocusScope IME](https://github.com/slint-ui/slint/issues/14292)、[memmap2 安全說明](https://docs.rs/memmap2/latest/memmap2/struct.MmapOptions.html#safety) 與 [VS Code Source Control](https://code.visualstudio.com/docs/sourcecontrol/overview)。

## 開發里程碑

表格依執行順序排列，crate 省略 stratapad 前綴。每列驗收另須符合對應功能清單與共同完成條件。

### V1 文件核心、編輯與比對

| 階段 | 交付內容 | Crate | 主要風險 | 完成證據 |
| --- | --- | --- | --- | --- |
| M0 | Workspace、CI、GUI 可行性 | app、core、xtask，其他 V1 原始 crate 僅空殼 | 中文輸入、捲動 | 記錄五項 Windows 結果，依下方核准範圍交接 M2 |
| M1 | F1 無 GUI 大檔核心、偵測、bench-open | core、xtask | 檔案截斷、索引邊界 | 空檔、BOM、EOL、取消、1GB 首屏資料、索引、跳行、私有記憶體 |
| M2 | F1 唯讀檢視、PageUp／Down、跳行、狀態列、跟隨 | app、core | DPI、超長行、輪替 | 實際首屏、任意拖曳捲軸、閒置 CPU、外部修改及 M0 交接的 GUI 驗收 |
| M3 | F2、F10 編輯、復原、安全存檔 | core、app | 資料與編碼損失 | 隨機編輯對照、1GB 中間編輯及存檔、失敗注入 |
| M4 | F3、F8 分頁、Session、書籤與歷史 | app、session、core | 帳戶目錄不可寫、歷史容量、失效路徑 | 重開、位置、版本還原、備份失敗保護、資料位置、排除及清理 |
| M5 | F6 搜尋、取代、結果、bench-search | search、core、app、xtask | Regex、結果暴增 | 1GB 搜尋、50 萬筆、取代復原 |
| M6 | F7 多檔搜尋 | search、core、app | 權限、取消 | 1 萬檔首筆、篩選與跳轉 |
| M7 | F5 除摺疊以外的閱讀功能 | syntax、app、core | 跨行語法 | 15 種模式與首屏上色 |
| M7A | F13 縮排、補齊、註解及行操作 | syntax、core、app | 誤補、IME | 逐語言情境、Unicode、Undo |
| M7B | F14 字詞、關鍵字及片段 | syntax、core、app | 提示卡頓 | 無 SDK、延遲、片段跳轉 |
| M8 | F5 巢狀摺疊 | syntax、app、core | 視覺位置偏移 | 行號、搜尋、書籤及編輯後定位 |
| M9 | F9、F13 矩形及多游標 | core、app | 中文、Tab、重疊 | 多位置編輯及整組復原 |
| M10 | F4 行 hash、Histogram、收合、同步、歷史比對、bench-diff | diff、core、app、xtask | 重複行、碰撞 | 100MB × 2、固定 Git 黃金案例區段數一致、切換不重算 |
| M11 | F4 行內差異、Inline、概覽、忽略條件 | diff、core、app、xtask | 超長行、峰值 | 1GB × 2 時間、峰值及釋放 |

### V1 工作區、Git 與交付

| 階段 | 交付內容 | Crate | 主要風險 | 完成證據 |
| --- | --- | --- | --- | --- |
| M11A | F11 Explorer、F3 工作區、F7 搜尋 | app、session、core、search | 大型目錄、重新命名 | 延遲展開、檔案操作、未存保護與還原 |
| M11B | F12 Git CLI、Repository、Source Control，F10／F11 標示 | git、app、session | 錯誤狀態、缺 Git | 對照實際 Git、外部更新與降級 |
| M11C | F12 History、Graph、Timeline、Blame | git、app、session、core | 歷史規模、Merge 關係 | 分頁、分支、Tag、重新命名與作者 |
| M11D | F12 串接 F4 Git Diff | git、diff、core、app | 來源與位置對應 | 逐對驗證來源、二進位與模式切換 |
| M11E | F12 Stage、Commit、Stash、Reset、Revert | git、app、diff | 修改遺失 | 含部分暫存的 HEAD／Index／Working Tree 對照及回復 |
| M11F | F12 Branch、Tag、Remote、同步、Worktree、Submodule | git、app、session | 認證與外部副作用 | 隔離 remote、多 checkout、拒絕推送、授權環境 HTTPS／SSH |
| M11G | F12 Merge、Rebase、Cherry-pick、Conflict Editor | git、diff、core、app | 錯誤覆寫 | 文字、刪除、重新命名衝突，Continue／Abort 與最終內容 |
| M12 | 第一版 UX、設定、快捷鍵、授權、封裝 | 全部 V1 crate | 發行大小、執行環境與平台差異 | F1–F14、設計稿第 01–12 頁、完整基準、首次使用者、OSS12–OSS15、Windows 免安裝驗收，記錄未達標數值與原因 |

### V2 與 V3

| 階段 | 交付內容 | Crate | 主要風險 | 完成證據 |
| --- | --- | --- | --- | --- |
| M13 | G1 排序與去重 | core、app、xtask | 空間與排序語意 | 64MB 邊界、峰值、取消清理與原檔不變 |
| M14 | G2 Hex | core、app、search | 位址與字元換算 | 1GB 捲動、跨列搜尋、尾列與切換 |
| M15 | G3 Code Explorer | syntax、app、session、core | 符號誤判 | D15 全語言、定位、大小上限及延遲更新 |
| M16 | G4 LSP 生命週期 | language、core、app | 授權、資源殘留 | 增量同步、逾時、異常降級與回收 |
| M17 | G5 提示與導覽 | language、app、core | 舊回應、位置錯誤 | 真實語言專案、跨檔案及 Unicode |
| M18 | G6 診斷、格式化、重構 | language、app、core、diff | 跨文件覆寫 | 修改預覽、復原及 V2 完整回歸 |
| M19 | H1 專案及工具鏈 | app、session、tools（按需） | 誤判、信任 | 多專案、缺 SDK、不受信任時不執行 |
| M20 | H2 Build、Run、Test、Stop | app、工具鏈模組 | 外部副作用 | 成功、失敗、取消、無殘留程序 |
| M21 | H3 Output、Problems、測試摘要 | app、core、工具鏈模組 | 輸出量及路徑 | 錯誤定位、大量輸出及 V3 完整回歸 |

## M0 執行清單與停止條件

僅在明確啟動 M0 後依序進行。使用受控穩定測試檔與最小定位／輸入原型，正式行索引留給 M1、編輯引擎留給 M3。

1. 核對三份文件、基準、Windows 驗收環境、Rust／Cargo／rustfmt／Clippy、建置工具與依賴。確認仍無 Git 後依 D02 建立本機基準及工作分支。
2. 建立 Cargo workspace、原始六個 crate（app、core、search、diff、syntax、session）、xtask 與 Cargo alias、最小依賴、格式及忽略規則。確認 library 無 Slint。暫不建立 git、language、tools。
3. 配置 Windows 的 Build／fmt／Clippy／Test，Linux 僅 core 測試。依 OSS13 納入依賴授權檢查。以固定 seed 產生 D07 語料、中英文、Tab、特殊字元與 100MB 單行。無遠端時如實列出未執行的 CI。
4. 參照設計稿第 02、12 頁建立最小 Slint 視窗、選單、編輯區、狀態列、平台快捷鍵及 DPI 換算。確認事件驅動重繪，依 D14 記錄冷啟動與 release 大小。在 Windows 以標準帳戶單獨複製 EXE 試開，記錄缺少的執行元件。完整免安裝驗收留在 M12。
5. 驗證快速偵測成本、受控 mmap、SAFETY、視窗附近讀取、水平裁切、連續捲動及記憶體。超長行不整行解碼，無關服務不得初始化。
6. 驗證隱藏 TextInput 的組字、確定、取消，捲動、視窗及游標移動後的候選框。測 Windows 新注音，補測倉頡、拼音、混合字型、組合字元、Tab、不同 DPI 與快捷鍵衝突。
7. 在 Windows 記錄下列五項，不以 CI 建置替代實際操作。

- [ ] Windows 用 mmap 開 1GB 檔、只畫可視行，依「捲動效能驗收（方案 A）」驗證每幀程式處理 < 16 ms、UI 單次工作約 2 ms 及依更新率判讀的顯示流暢度。自動連續更新另以拖曳和滾輪實測核對
- [ ] 閒置 10 秒後 CPU < 0.5%（確認沒有持續重繪）
- [ ] Windows 新注音能透過隱藏 TextInput 輸入中文，選字框出現在游標旁
- [ ] 英文等寬字型搭配中文能正確 fallback，全形字與游標欄位對齊
- [ ] Windows 選單與 Ctrl+O、Ctrl+W 行為一致，組字時不誤觸

**報告與停點**　將環境、版本、方法、數據、UI 證據、已知限制及 Slint 結論寫入 `docs/m0-spike.md`、`docs/checklists/m0.md` 與 `docs/bench.md`。任一項失敗先停下回報，缺 Windows 證據則標未完成。短期無解才提出 winit 管視窗／輸入與自繪文字的跨平台備援，等待決定。未獲授權不得進入下一階段。

**已核准的 M0 交接範圍**　本次核准的開發基準保留 Slint。M0 如實記錄 Windows 原型各項結果，已回報的 GUI 缺口由 M2 正式閱讀介面驗收，包括空白視窗冷啟動、首屏、繪製預算、長間隔、實際呈現、同一讀取路徑的手動捲動、微軟正黑體與跨 DPI 欄界，以及新版 IME、選單和快捷鍵回歸。不得將待驗項記為通過。其他必要修正完成、當前版本 CI 與獨立審查通過且無未結問題後，才合併並啟動已授權的 M1。

## 共同完成條件與驗收

- 在當階段驗收清單記錄適用的 OSS 項目及證據。M0 核對 MIT 條文與依賴檢查，M7／M7B 查語法、主題及片段，M11B 查 Git，M16 查語言服務，M19 起查工具鏈。首次公開前確認權利、敏感資料及商標，每次發行重查實際封裝。

- 每階段建置 Windows 版，通過 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。Linux CI 僅測 core。未執行或缺 Windows 證據的項目不得標為通過。
- 將每一項功能及適用 UX 條件對應到自動測試或 `docs/checklists/<milestone>.md` 內可重現的手動步驟。記錄輸入、預期與實際結果、Windows 證據、未完成項目及限制。每個 GUI 階段檢查原生互動、IME、焦點及閒置 CPU。
- 效能階段用固定機器、版本與語料重複跑 release，分冷暖快取。附加到 `docs/bench.md`，列 OS、硬體、檔案大小、首屏、索引、私有記憶體、閒置 CPU 與當階段指標。分別報告處理時間及畫面間隔的中位數、P95、P99、最大值，依方案 A 記錄超支與漏幀。不得以平均值取代逐幀門檻。
- 另做整合及失敗測試，包含跨 crate 文件生命週期、外部截斷、權限不足、磁碟滿、文件消失、取消及過期結果。測量啟動至關閉的資源釋放。
- Git 以隔離的本機 bare remote、測試 checkout、多分支、多 Commit、未提交、部分暫存及衝突驗證，避免寫入使用者的 Repository。語言及工具鏈測試涵蓋缺 SDK、不受信任、取消、異常退出與大量輸出。

### 設計稿與 Windows 免安裝驗收

- 每個 GUI 階段在驗收清單註明對應頁次、操作步驟、Windows 截圖與設計差異原因。以操作流程、資訊層級及可辨識狀態為準。核對縮放、窄視窗、深淺主題、滑鼠與鍵盤操作，靜態設計稿不能替代 Windows 實際操作證據。
- M12 在乾淨的 Windows 11 標準帳戶，僅複製 release EXE 到允許執行但不可寫入的目錄。離線雙擊，確認無安裝、提權或首次設定要求，不依賴開發機環境。缺少 Git、語言服務與 SDK 時，仍能開啟大型 log、搜尋、比對兩檔及在可寫目錄編輯與存檔。
- 儲存偏好、書籤與符合 D11 的測試檔，重啟及移動 EXE 後核對同帳戶的設定、Session 和本機歷史。換帳戶確認資料隔離，檢查 EXE 旁與專案內未新增應用程式資料。另測使用者資料目錄無法寫入、清除最近開啟清單，以及移除 EXE 後原檔與帳戶資料仍保留。
- 記錄測試環境、帳戶權限、成品大小、外部工具狀態、實際寫入位置及限制。V2、V3 發行時重驗 Windows 免安裝與缺少外部工具的降級行為。

### GUI 驗收 UX01–UX20

| ID | 驗收 | ID | 驗收 |
| --- | --- | --- | --- |
| UX01 | 初次可找到開檔與開資料夾 | UX02 | 不讀手冊可發現主要功能 |
| UX03 | 高頻操作以 1～2 步完成 | UX04 | 主要操作有可見按鈕或選單 |
| UX05 | 不記快捷鍵也能完成工作 | UX06 | 圖示 Tooltip 說明用途及快捷鍵 |
| UX07 | 專業名詞有易懂名稱及說明 | UX08 | 進階功能預設收合 |
| UX09 | 文件、唯讀、未存、Git 狀態可區分 | UX10 | 長工作有進度及安全取消 |
| UX11 | 錯誤說明原因、影響、下一步 | UX12 | 危險操作先揭露範圍及回復限制 |
| UX13 | 深淺色清晰可讀 | UX14 | 狀態有色彩以外的提示 |
| UX15 | 高 DPI、縮放、視窗變動不錯位或截斷 | UX16 | 快捷鍵符合平台操作習慣 |
| UX17 | 自動偵測不干擾工作 | UX18 | 焦點清楚，面板關閉後正確返回 |
| UX19 | 完成提示不遮擋必要操作或干擾中文組字 | UX20 | 外部服務未安裝仍可使用基本功能 |

M12 規劃邀請 5 位未用過 Stratapad 的目標使用者，不提供操作教學，記錄提示次數、卡住位置與改善。任務包含開啟大型 log、搜尋並定位 ERROR、切換編碼、比對文件、僅顯示差異、撰寫程式並接受提示、查 Git History、查看前版差異、還原 Local History、在測試庫 Stage 指定修改並 Commit。基本任務獨立成功率目標 ≥ 90%，危險操作零誤執行。自動測試無法替代真人證據。

### 測試策略與語料

| 層級 | 做法 | 何時跑 |
| --- | --- | --- |
| 單元測試 | 行索引、編碼偵測、piece table、搜尋位置、diff 結果，與簡單實作（整檔讀進 `String`）對照 | 每次 commit，CI |
| Property-based 測試 | proptest 隨機插入 / 刪除 / undo / redo，內容與對照實作一致 | 每次 commit，CI |
| 黃金檔測試 | 比對結果與 `git diff --no-index --histogram` 的差異區段比較 | 每次 commit，CI |
| 效能基準 | `bench-open`、`bench-search`、`bench-diff` CLI 輸出時間與私有記憶體（Windows 用 `GetProcessMemoryInfo` 的 PrivateUsage） | 工具對應階段起，本機 1GB 檔 |
| 閒置 CPU | 開檔後不操作 10 秒，用工作管理員或 Process Explorer 看 CPU | 每個 GUI 里程碑結束 |
| 手動檢查 | 該里程碑驗收清單逐條操作 | 每個里程碑結束 |

用 `cargo xtask gen-testdata` 在 `testdata/` 產生固定語料與修改版，禁止提交超過 1MB 的檔案。

- 空檔、只有一行、結尾沒有換行、CRLF / LF / CR 混用
- UTF-8 有無 BOM、UTF-16 LE / BE、Big5（繁中 log）
- 一整行 100MB 的超長行（確認水平方向也只處理可視範圍）
- 含 NUL 的半二進位檔
- 1GB log（約 1,600 萬行）與它的修改版，用於搜尋與比對
- 中文、Emoji、Tab、組合字元、超長 JSON、15 種語言模式，另建大量重複行及完全不同的兩份文件。測試專案需能在隔離環境重現 Git、LSP、工具鏈與歷史容量邊界。

原規格產生器的語料約定供 D07 對照。大小為 64 或 1024 MiB，逐行串流至目標大小。預設 seed 42，UTF-8，LF 或 CRLF，每行九位補零流水號、隨機標籤及 3～12 個詞，空格分隔。詞庫為 `INFO WARN ERROR DCT SWT 測試站 晶圓 handler prober timeout 重試`。修改版預設 seed 7，每 5,000 行隨機刪除該行、替換首個 `INFO` 為 `INF0` 或插入 `inserted line`。記錄實際行數與變更，避免將未命中的替換算作差異。

<details>
<summary>原版 Python 語料範例（僅供對照）</summary>

保留原始隨機序列及變體規則供回查。正式產生工具依 D07，CI 不需要 Python。

```python
# gen_testdata.py  用法：python gen_testdata.py big.log 1024 [--crlf]
import argparse, random

p = argparse.ArgumentParser()
p.add_argument("path")
p.add_argument("size_mb", type=int)
p.add_argument("--crlf", action="store_true")
p.add_argument("--seed", type=int, default=42)
a = p.parse_args()

rnd = random.Random(a.seed)
eol = "\r\n" if a.crlf else "\n"
words = ["INFO", "WARN", "ERROR", "DCT", "SWT", "測試站", "晶圓",
         "handler", "prober", "timeout", "重試"]
target = a.size_mb * 1024 * 1024
written, n, buf = 0, 0, []
with open(a.path, "w", encoding="utf-8", newline="") as f:
    while written < target:
        n += 1
        body = " ".join(rnd.choice(words) for _ in range(rnd.randint(3, 12)))
        line = f"{n:09d} {rnd.choice(words)} {body}{eol}"
        buf.append(line)
        written += len(line.encode("utf-8"))
        if len(buf) >= 10000:
            f.write("".join(buf))
            buf.clear()
    f.write("".join(buf))
```

**產生比對用的修改版**（每 N 行隨機刪除、修改或插入一行）

```python
# make_variant.py  用法：python make_variant.py big.log big_b.log --every 5000
import argparse, random

p = argparse.ArgumentParser()
p.add_argument("src")
p.add_argument("dst")
p.add_argument("--every", type=int, default=5000)
p.add_argument("--seed", type=int, default=7)
a = p.parse_args()

rnd = random.Random(a.seed)
with open(a.src, "rb") as fi, open(a.dst, "wb") as fo:
    for i, line in enumerate(fi, 1):
        if i % a.every == 0:
            k = rnd.randint(0, 2)
            if k == 0:
                continue                                  # 刪除這行
            if k == 1:
                line = line.replace(b"INFO", b"INF0", 1)  # 修改一個字元
            else:
                fo.write(b"inserted line\n")              # 插入新行
        fo.write(line)
```

</details>
