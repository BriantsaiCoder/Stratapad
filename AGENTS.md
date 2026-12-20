# Stratapad v3.0｜專案執行指引

[docs/SPEC.md](docs/SPEC.md) 是方案 B 的完整規格正本。開始任何階段前，讀取其「已確認決策 D01–D15」、「開源合規規範 OSS01–OSS15」、「開檔前偵測與服務啟用」、「桌面 UI/UX 設計基準」、「Windows 免安裝與資料位置」、「架構與模組切分」、當階段功能、里程碑表與共同完成條件。維護規格時同步核對本指引，`CLAUDE.md` 和 `AGENTS.md` 必須逐字一致。

## 範圍與順序

三版共 23 個功能群組、31 個里程碑。規格確認不會啟動實作。使用者已授權按順序自動完成所有里程碑，例行決策採推薦方案。一次只執行一個里程碑，每階段獨立開 PR，當前版本 CI 與獨立審查通過後合併，再進入下一階段。

| 版本 | 順序 | 範圍 |
| --- | --- | --- |
| V1（22） | M0–M7 → M7A → M7B → M8–M11 → M11A → M11B → M11C → M11D → M11E → M11F → M11G → M12 | F1–F14。大檔、Session、Local History、搜尋、15 種語法模式、自動縮排與補齊、Snippets、多游標、Diff、Explorer、完整 Git |
| V2（6） | M13 → M14 → M15 → M16 → M17 → M18 | G1–G6。排序、Hex、Code Explorer、LSP、智慧導覽、診斷與重構 |
| V3（3） | M19 → M20 → M21 | H1–H3。偵測本機工具鏈、Build／Run／Test、Output 與 Problems |

不提前建立後續模組。平台 PR／MR、Issue、CI Dashboard、外掛、協作、AI 生成等依規格排除。整合 Terminal 與完整 Debugger 仍待評估。

## 已確認決策摘要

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

## 桌面 UI/UX 設計基準

已確認的第一版設計稿為 `Stratapad-Desktop-UX.pdf`（16 頁，1280 × 800），可編輯原稿為 `Stratapad-UX-20261220.pen`。依規格「設計稿頁次與驗收對照」逐階段核對，V1 對應第 01–12 頁、V2 第 13–15 頁、V3 第 16 頁。Pencil 僅供設計，產品使用 Rust + Slint 桌面 GUI。畫面尺寸、示例資料與替代字型僅供參考，實際視窗需支援縮放與平台字型。

- 以文件為主。常用操作可從具名按鈕或選單找到，進階選項預設收合。無 Session 顯示開始畫面，有 Session 依偏好還原。單開大型 log 保留閱讀、搜尋與跟隨檔尾，開專案才展開檔案總管，進入比對才顯示比對工具列。
- 沿用 Windows 視窗選單與 Ctrl 快捷鍵、macOS 系統選單與 Command 快捷鍵。使用中性底色、深淺主題與藍綠色選取提示，狀態同時用文字或符號表達。Diff 以綠色 +、紅色 −、琥珀色 ~ 區分增刪改，另標出行內差異。
- 分頁、可收合側欄與底部面板保留文件焦點和位置。狀態列可查模式與停用原因。清楚區分未存、未暫存、已暫存、Git 歷史與本機歷史。還原或捨棄前說明影響、保護方式與回復限制。

## Windows 免安裝與資料位置

- 交付單一 `stratapad.exe`。在允許執行的 Windows 11 上，標準使用者雙擊即可開檔，無須安裝精靈、系統管理員權限、首次設定或額外安裝執行環境。基本編輯、搜尋及兩檔比對可離線使用。Git、LSP、SDK 與工具鏈按需使用本機工具，缺少時僅限制相依功能，不自動安裝。
- 透過 `directories` 取得目前使用者的 Stratapad 設定與資料目錄，保存偏好、快捷鍵、最近開啟清單、Session、書籤及符合 D11 的 Local History。這些資料不隨 EXE 移動，不寫到 EXE 旁或專案目錄，不另設隨身模式。原始文件與 Git 儲存庫留在原處。F2 安全存檔仍在目標檔同目錄建立暫存檔。
- 「設定 → 資料與隱私」可開啟資料目錄、設定啟動還原與舊版保留、管理排除清單及清除最近開啟清單。提示歷史可能含原始碼或文件內容。清除清單不刪原檔或歷史，移除 EXE 也不清除帳戶資料。資料目錄不可寫時說明受影響項目，保留基本閱讀與編輯能力，不改寫到 EXE 旁。

## 專案邊界

- Windows 與 macOS 共用 Rust + Slint。產品、視窗、About、設定目錄用 Stratapad，macOS 用 `Stratapad.app`。所有 package 加 `stratapad` 前綴，`crates/app` 的 package 和執行檔用 `stratapad`。PSPad 僅可事實性描述，禁止用於產品、視窗、bundle ID、套件命名或複製其程式碼、圖示與介面資產。
- M0 建立 app、`stratapad-core`、`stratapad-search`、`stratapad-diff`、`stratapad-syntax`、`stratapad-session` 及 `stratapad-xtask`。Explorer 留在 app。M11B 加 `stratapad-git`，M16 加 `stratapad-language`，V3 按需評估 `stratapad-tools`。library 不依賴 app 或 Slint。
- `#[cfg(target_os)]` 僅限 `core::file_source` 與 `crates/app/src/platform/`。mmap 相關 unsafe 只在 FileSource，附 SAFETY。macOS 讀前查長度，縮小即棄用舊映射安全重開。檢查仍有 SIGBUS 競態，Tail Follow、網路磁碟與穩定性不明時遵循 D06。
- 測試外禁用 `fs::read`／`read_to_string` 或整份載入使用者文件。共用 FileSource、每 1,000 行的稀疏 LineIndex、Piece Table 與有版本的 Buffer。路徑用 Path／PathBuf。存檔保留編碼、BOM、EOL，先寫同目錄暫存檔再安全取代，失敗保留原檔與未存修改。
- 開檔前有限抽樣，保守決策後立即顯示，耗時確認留在背景。只繪製、上色與計算可視範圍附近的行內差異，超長行也水平裁切。UI 單次工作預算約 2 ms。重工作用有界佇列、channel、進度及取消旗標，丟棄過期結果，關閉時釋放資源。只在輸入或背景結果到達時重繪。
- 自繪編輯區先用游標旁的隱藏 Slint TextInput 處理 IME。用 unicode-width 計算欄寬（全形字 2 欄），unicode-segmentation 按字素移動。分清 byte、行、字素、顯示欄、視覺列及 LSP 位置。快捷鍵、選單及焦點依平台習慣，保護組字。
- Git、Diff、Local History、語法及外部服務按需初始化。Diff 自動標示行與字元，切換「顯示全部／僅顯示差異」不重算。分清 Buffer、磁碟、Index、HEAD。忽略條件不可改變 Stage。保護未存內容及 main／master，不自動 Force Push。危險操作預覽影響及復原限制。
- 偵測不授權安裝、腳本、Git 寫入、Build 或 Run。先核對工作區信任與使用者操作。保護憑證、遮蔽輸出。LSP 多文件修改先預覽與核對版本。子程序需安全停止及回收。
- 未列入規格的依賴須先說明並取得同意。library 用 thiserror，anyhow 限 app／xtask。用 tracing，app 以 tracing-subscriber（僅 fmt）處理一般診斷，禁止 library 內 println!。程式註解與 commit 訊息用英文，文件可用繁體中文。測試語料由 D07 產生，禁止提交超過 1MB 的檔案。

## 完成與停止條件

依 SPEC「捲動效能驗收（方案 A）」分三項驗證。每幀程式處理時間 < 16 ms，計入請求準備、背景讀取與資料處理、UI 套用及繪製。UI 執行緒單次工作預算約 2 ms，分項記錄超支。另依螢幕更新率追蹤顯示流暢度、漏幀與長延遲，列出佇列、等待及完整畫面間隔。繪製回呼估算與實際呈現分開，間隔 ≥ 16 ms 只供歷史對照。自動量測需核對畫面確實前進，另實測拖曳與滾輪。未取得呈現證據或未確認容許比例時保留待驗。

依規格「共同完成條件與驗收」逐階段記錄適用的 OSS 證據，包含 M0 的依賴授權檢查、首次公開前查核與每次正式發行的封裝複核。

1. M0 按規格「M0 執行清單與停止條件」逐步進行。在 Windows 11 驗證 1GB 捲動、閒置 CPU、中文 IME 候選框、字型與欄位、平台快捷鍵。寫入 `docs/m0-spike.md`。任一未核准的失敗先停下回報，缺 Windows 證據維持未完成。本次核准的開發基準保留 Slint。M0 如實記錄 Windows 原型各項結果，已回報的 GUI 缺口由 M2 正式閱讀介面驗收，包括空白視窗冷啟動、首屏、繪製預算、長間隔、實際呈現、同一讀取路徑的手動捲動、微軟正黑體與跨 DPI 欄界，以及新版 IME、選單和快捷鍵回歸。不得將待驗項記為通過。其他必要修正完成、當前版本 CI 與獨立審查通過且無未結問題後，才合併並啟動已授權的 M1。變更 GUI 方案須另行確認。
2. 每階段須建置 Windows 版並通過 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。Linux CI 僅測 core。
3. 每項驗收對應自動測試或 `docs/checklists/<milestone>.md` 的手動步驟。GUI 記錄設計稿頁次、Windows 截圖及差異，核對 UX01–UX20、原生互動、CPU、DPI 及 IME。M12 規劃首次使用者測試。Git 及工具鏈在隔離測試環境驗證。
4. 效能成果附加至 `docs/bench.md`，列 OS、硬體、檔案大小、首屏、索引、私有記憶體、閒置 CPU 與適用基準。外部程序另列總成本。依規格區分目標與實測，未驗證不得宣告通過。
5. 依規格「設計稿與 Windows 免安裝驗收」，M0 試開單一 EXE 並量測大小，M4 核對資料位置與還原保護。M12 在乾淨 Windows 11 標準帳戶驗證離線執行、EXE 目錄唯讀、缺少外部工具、帳戶隔離、移動及移除 EXE。V2、V3 發行時重驗。
