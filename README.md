# Stratapad

Stratapad 是使用 Rust 與 Slint 開發的桌面文字編輯器，目標是快速閱讀大型文字檔，並提供 Windows 免安裝版本。

目前是 M0 技術原型，只能讀取專案產生的測試檔。輸入測試不會寫回檔案。一般文件的開啟、編輯及儲存仍在開發中。

## 在 Windows 試用原型

在已備妥 Rust stable 與 Windows 建置工具的環境，從儲存庫根目錄執行以下指令。產生器會建立一組合成資料，包含兩份約 64 MiB 的記錄檔及一份 100 MiB 的單行檔。已有完整資料時可略過第一行。

```powershell
cargo xtask gen-testdata --ci
cargo run --release --locked -p stratapad -- --ci
```

詳見[開發規格](docs/SPEC.md)、[Windows 驗收紀錄](docs/checklists/m0.md)與[效能量測](docs/bench.md)。

## 授權

Stratapad 自有原始碼與文件採 [MIT License](LICENSE)。使用、修改或散布時請保留著作權與授權聲明。

第三方程式庫、商標及截圖中的第三方內容各自保留原有權利。桌面版採用 [Slint Royalty-free 2.0](https://slint.dev/legal/royalty-free/)，從「說明 → 關於 Stratapad」可開啟 `AboutSlint`。自行散布編譯成品時，請逐項核對隨附元件的授權、署名和必要聲明。
