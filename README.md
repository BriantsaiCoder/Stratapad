# Stratapad

Stratapad 是使用 Rust 與 Slint 開發的桌面文字編輯器，目標是快速閱讀大型文字檔，並提供 Windows 免安裝版本。

目前可以開啟、編輯及安全存檔大型文字檔，提供多分頁、Session 還原、書籤、Local History（M4），單檔搜尋與取代（M5），以及多檔搜尋（M6），在 Windows 11 虛擬機逐階段驗收。語法上色排在 M7。以下是開發路線，功能完成狀態以[驗收紀錄](docs/checklists/)為準。

## 開發路線

| 版本 | 里程碑 | 目標 |
| --- | --- | --- |
| V1 | M0–M12，含字母階段 | 編輯大型文件、搜尋、Diff、Local History、工作區及 Git |
| V2 | M13–M18 | 程式碼導覽、智慧提示、診斷及重構 |
| V3 | M19–M21 | 偵測本機工具鏈、建置、執行、測試及錯誤定位 |
| V4 | M22–M29 | 輕量 IDE，整合終端機、除錯、測試與專案管理 |
| V5 | M30–M39 | 可選用的 AI 助理與 Agent，支援 Log 分析、審查、隔離修改及驗證 |

設計以離線使用為優先。官方核心功能免費、無廣告，無須註冊或訂閱。AI 預設關閉，可選本機模型或另行授權的雲端服務。外部工具和模型各有授權及資源需求，雲端服務可能另計費。覆蓋率、效能分析、資料庫與多 Agent 列為後段選配評估。

## 在 Windows 試用開發版

在已備妥 Rust stable 與 Windows 建置工具的環境，從儲存庫根目錄執行以下指令。產生器會建立一組合成資料，包含兩份約 64 MiB 的記錄檔及一份 100 MiB 的單行檔。已有完整資料時可略過第一行。

```powershell
cargo xtask gen-testdata --ci
cargo run --release --locked -p stratapad -- --ci
```

## 測試大檔核心

M1 提供唯讀命令列量測。以下指令使用上面產生的合成檔，也可以換成自己的文字檔路徑。

```powershell
cargo xtask bench-open testdata/ci/big.log
```

結果包含初始資料準備時間、索引、跳行及 Windows 私有記憶體。實際畫面呈現時間在 M2 測試。詳見 [M1 清單](docs/checklists/m1.md)。

詳見[開發規格](docs/SPEC.md)、[Windows 驗收紀錄](docs/checklists/m0.md)與[效能量測](docs/bench.md)。

## 授權

Stratapad 自有原始碼與文件採 [MIT License](LICENSE)。使用、修改或散布時請保留著作權與授權聲明。

第三方程式庫、商標及截圖中的第三方內容各自保留原有權利。桌面版採用 [Slint Royalty-free 2.0](https://slint.dev/legal/royalty-free/)，從「說明 → 關於 Stratapad」可開啟 `AboutSlint`。自行散布編譯成品時，請逐項核對隨附元件的授權、署名和必要聲明。
