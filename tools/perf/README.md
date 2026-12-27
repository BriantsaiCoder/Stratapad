# Windows 11 VM 效能量測

只對本機受信任的測試程式和 D07 合成資料操作。保留 VM、顯示及電源設定，關閉無關負載。用一般權限的 Windows PowerShell 5.1 從專案根目錄執行。第一次使用才產生資料，有舊版巢狀資料時請指定實際路徑。診斷組建和腳本不隨產品散布。

```powershell
cargo xtask gen-testdata
cargo build --locked --release -p stratapad --features perf-trace
.\tools\perf\test.ps1
$run = '.\tools\perf\windows-perf.ps1'
$args1 = @{Exe='target\release\stratapad.exe'; Fixture='testdata\local\big.log'}
$base = & $run @args1 -Mode Bench
Get-Content -Raw "$base\report.json" | ConvertFrom-Json | Select-Object -ExpandProperty Runs
# Rebuild with the same options after the change.
& $run @args1 -Mode Bench -Baseline "$base\report.json"
& $run @args1 -Mode Wheel
& $run @args1 -Mode Drag
& $run @args1 -Mode Blank
& $run @args1 -Mode Idle
```

每次產生獨立的 `target\perf\<GUID>`，預設五輪。可用 `-Rounds 1` 做工具自測。每輪保留 stderr 原始記錄，全部有效才寫 report.json。無法確認位置、更新率、退出原因、樣本完整性或比較環境時應重測。用同樣模式、輪數、資料、硬體、視窗和更新率的報告比較。負的時間差代表改善。另記錄 Git 版本和快取狀況。計算檔案雜湊會預熱快取，這組數據不能當成冷啟動成績。

- Bench 走既有 --bench，每輪往下捲動 300 次，各 3 行。核對逐幀首列、最終第 901 行、慢幀及回呼間隔統計。程式因超時結束時保留 ExitCode 1 和慢幀，工具仍可成功。其他異常退出會中止。保留第一幀開檔到捲動的間隔以便交叉核對。
- Wheel 與 Drag 請保持檢視器在最前面。Wheel 在約兩秒內向這個視窗送出 120 個滾輪訊息，核對第 361 行。InputsWithoutSeparateDraw 僅表示沒有獨立回呼的輸入數。Drag 在前景等待 1.5 秒後提供約十秒拖曳垂直捲軸，須移離首列，另記錄路徑和放開位置。兩者把首屏到首次移動的間隔另列為 OpenToMovementMs，工作時間仍從首次移動計算。人為停頓要另查。自動訊息無法取代實際手動操作。
- Wheel 使用 Windows 高解析度計時器，以同一起點排定 60 Hz。每輪 Wheel.SendTicks、ReturnTicks 記錄 PostMessageW 呼叫前與成功後的 Stopwatch 時戳，除以 Frequency 可換算為秒。每輪另存 <code>輪次.wheel.json</code>，中斷時未取得的時間為 0。Wheel.PostMessage 列出送出呼叫耗時（ms），Wheel.Gap 為 119 個輸入間隔的分布（ms）。Wheel.LongIntervals 計算 ≥25 ms，Wheel.Under5Ms 計算 <5 ms。保留延遲與追趕樣本，不能當成程式接收時間或從回呼間隔扣除。比較時須使用相同 Wheel.Schedule，舊報告需重新量測。
- Blank 記錄程式內第一次繪製回呼。Idle 開啟檔案後等待 12 秒，再量十秒程序 CPU（單核心為 100%）與結束時私有記憶體。須另確認已完成索引及無工作，否則只作診斷。
- trace1 標頭依序為首次回呼 ns、視窗寬高 px、更新率 mHz、縮放、失效旗標。frame 欄位為首列及相對啟動的請求、送出、開始讀取、讀完、送達、套用完成、繪製前後時間 ns。上限共 4,096 筆，超限整輪失效。報告採最近排名百分位數，單位 ms。Work 加總準備、讀取、套用、繪製。另列等待、回呼間隔與超支。CallbackBudgetMet 只涵蓋已量測的處理和 UI 預算。FullAcceptance 固定為 Not assessed。首屏可操作性、未插樁主測、背景送畫、逐幀實際呈現與像素一致性另驗。

## 獨立診斷

只在隔離 VM 的系統管理員 PowerShell 執行 `.\tools\perf\trace.ps1 -Seconds 30`。看到啟動訊息後從一般權限視窗重跑一輪。既有 NT Kernel Logger 會阻擋啟動。若強制中斷，用 `logman query -ets` 確認，只停止確知由本輪建立的工作階段。追蹤採限量環形檔，須檢查涵蓋範圍與丟失事件。ETL 是全系統記錄，可能含機密。原始記錄、畫面及 ETL 留在測試環境，禁止上傳或提交。以程序、執行緒、時間與提交編號比對事件，無法配對的畫面保留待驗。

使用 `.\tools\perf\compare-pixels.ps1 -Reference a.png -Actual b.png` 比對同尺寸、同位置、同內容的無損畫面裁切。任何 RGB 差異都會失敗。遇到遮罩或浮水印先移至無遮擋處重測。

報告格式第 2 版會逐輪列出 Cache，拒絕混用舊格式或不同快取條件。OpeningRedraws 計入移動前重畫第 1 行的次數。FirstMovementRow 和 FirstRequestToDrawMs 可用來查首次捲動延遲。DragPrompt 記錄提示起訖 UTC，Drag 的時間只描述整輪觀測到的位置變化。即使在提示前滾動過，也無從僅靠首列證實拖曳，因此手勢一律標成 Unverified，禁止用 Drag 搭配 -Baseline。另以操作錄影或人工核對在提示區間內按住、拖曳和放開的位置。

受測程式達到程序截止時間（124）或未完成記錄時，查看 failure.json 的模式、輪次、退出碼、原因及原始 log 位置。尚在執行就中止量測時，退出碼可能為空值。這些情況都不能用來比較版本。完整 300 幀且明確回報處理超支（1）的樣本仍可比較。

有效輪次全部收齊後先寫獨立的 report.json。指定 -Baseline 時，差值另存 comparison.json。若基準不相容則保留獨立報告，把原因另寫入 comparison-error.txt，該次比較失敗。基準檔請使用原始 report.json。

M2-B 使用 trace2，在原標頭尾端附上預讀記錄數。舊 trace1 只供無預讀的基準版本使用。每筆 prefetch 包含原請求送出時間、準備鄰列的耗時（ns）及 ready 或 cancelled。Read 計入讀取整個區塊的成本，預讀只處理已讀入資料。WithPrefetch 在 Work 上加回按送出時間配對的預讀，兩段工作可能與繪製重疊。SlowWithPrefetch 列出合計 ≥16 ms 的首列。PrefetchTotalMs 包含未配對項目。缺少記錄時拒絕樣本，UnpairedPrefetch 非零時 CallbackBudgetMet 為空值，須另查。

預設要求 trace2。必須重跑沒有預讀功能的舊版基準時，核對該版來源和 EXE 雜湊後才加 `-LegacyNoPrefetch`，該輪會標記 LegacyNoPrefetch。此選項只收 trace1，不適用於任何會做預讀的版本，包括曾經沿用 trace1 的開發中版本。一般版本比較可以直接使用已確認的舊基準報告。
