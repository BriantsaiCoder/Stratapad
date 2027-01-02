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

每次產生獨立的 `target\perf\<GUID>`，預設五輪。可用 `-Rounds 1` 做工具自測。每輪保留 stderr 原始記錄，全部有效才寫 report.json。無法確認位置、更新率、退出原因、樣本完整性或比較環境時應重測。用同樣模式、輪數、資料、硬體、視窗和更新率的報告比較。負的時間差代表改善。另記錄 Git 版本和快取狀況。計算檔案雜湊會預熱快取，這組數據不能當成冷啟動成績。加上 `-Cold` 會在每輪啟動前以不經快取的方式開啟 EXE 與語料，要求 NTFS 捨棄檔案快取。工具不驗證結果，已載入的 EXE 映像可能仍在記憶體，Cache 欄位會分開標示。已載入的系統 DLL 不受影響，等同開機後首次啟動須另測。

- Bench 走既有 --bench，每輪往下捲動 300 次，各 3 行。核對逐幀首列、最終第 901 行、慢幀及回呼間隔統計。程式因超時結束時保留 ExitCode 1 和慢幀，工具仍可成功。其他異常退出會中止。保留第一幀開檔到捲動的間隔以便交叉核對。
- Wheel 與 Drag 請保持檢視器在最前面。Wheel 在約兩秒內向這個視窗送出 120 個滾輪訊息，核對第 361 行。InputsWithoutSeparateDraw 僅表示沒有獨立回呼的輸入數。Drag 在前景等待 1.5 秒後提供約十秒拖曳垂直捲軸，須移離首列，另記錄路徑和放開位置。兩者把首屏到首次移動的間隔另列為 OpenToMovementMs，工作時間仍從首次移動計算。人為停頓要另查。自動訊息無法取代實際手動操作。
- 驗收單頁上限時加上 `-Control`（Bench、Wheel、Drag 可用）。每輪前後各跑 10 秒對照：兩條執行緒每秒醒來 60 次，各做固定 2 ms 計算，期間不執行檢視器。計算量在開始前以同樣節奏校準一次，之後不變。report.json 的 Control 列出計算時間分布、樣本數、≥16 ms 次數（Over、SegmentOver）與檢視器超標頁數（Pages、PagesOver），逐筆原值另存 control.json。每輪的 OverPages 列出合計 ≥16 ms、任一 UI 工作 ≥8 ms 的首列，PagesOver 再加上頁面以外的 SlowUi。PageLimitP 為單側 Fisher 精確檢定的 p 值，也就是檢視器不比對照差時，仍會出現這麼多超標的機率。p ≥ 0.05 時 PageLimitMet 為真，未配對預讀存在時兩者為空值。它只判定單頁上限，也不判斷原因：經證實由檢視器造成的超標，不論 p 值都未通過。輸入延遲用 report.ps1 的 `Get-FisherP` 以同樣方式計算。≥50 ms 的停頓不適用對照：Control.DisplayStalls 為實際顯示停頓總數，每輪的 DisplayStalls 與 StallCandidates（完成間隔）列出位置，須逐筆查原因。驗收用 `-Rounds 20`，Control.DisplayLongPercent 與 Control.UiDraw 為全部輪次合計的顯示長間隔比例與 UI 繪製分布，分別須 ≤1%、P99 <2 ms。沒有顯示紀錄時長間隔與停頓數為空值，不得當成通過。其他門檻仍須另查。對照中位數超過 3 ms 時拒絕採計並列出中位數，各輪資料仍保留在沒有 Control 的 report.json。
- Slint 以最近一次滑鼠移動的位置判定滾輪目標。取得焦點後先把指標移進文字區，停在標題列會讓整輪沒有捲動，工具會回報 Incomplete movement。
- Wheel 使用 Windows 高解析度計時器，以同一起點排定 60 Hz。每輪 Wheel.SendTicks、ReturnTicks 記錄 PostMessageW 呼叫前與成功後的 Stopwatch 時戳，除以 Frequency 可換算為秒。每輪另存 <code>輪次.wheel.json</code>，中斷時未取得的時間為 0。Wheel.PostMessage 列出送出呼叫耗時（ms），Wheel.Gap 為 119 個輸入間隔的分布（ms）。Wheel.LongIntervals 計算 ≥25 ms，Wheel.Under5Ms 計算 <5 ms。保留延遲與追趕樣本，不能當成程式接收時間或從回呼間隔扣除。比較時須使用相同 Wheel.Schedule，舊報告需重新量測。
- Blank 記錄程式內第一次繪製回呼。程式會還原上次的分頁，所以量測前要先移開測試帳戶的 `%LOCALAPPDATA%\Stratapad\data\session.json`。沒移開時會開到舊檔案，工具回報 Invalid blank run。Idle 開啟檔案後等待 12 秒，再量十秒程序 CPU（單核心為 100%）與結束時私有記憶體。須另確認已完成索引及無工作，否則只作診斷。
- trace1 標頭依序為首次回呼 ns、視窗寬高 px、更新率 mHz、縮放、失效旗標。frame 欄位為首列及相對啟動的請求、送出、開始讀取、讀完、送達、套用完成、繪製前後時間 ns。上限共 4,096 筆，超限整輪失效。報告採最近排名百分位數，單位 ms。Work 加總準備、讀取、套用、繪製。另列等待、回呼間隔與超支。CallbackBudgetMet 只涵蓋已量測的處理和 UI 預算。FullAcceptance 固定為 Not assessed。首屏可操作性、未插樁主測、背景送畫、逐幀實際呈現與像素一致性另驗。

## 獨立診斷

只在隔離 VM 的系統管理員 PowerShell 執行 `.\tools\perf\trace.ps1 -Seconds 30`。看到啟動訊息後從一般權限視窗重跑一輪。既有 NT Kernel Logger 會阻擋啟動。若強制中斷，用 `logman query -ets` 確認，只停止確知由本輪建立的工作階段。追蹤採限量環形檔，須檢查涵蓋範圍與丟失事件。ETL 是全系統記錄，可能含機密。原始記錄、畫面及 ETL 留在測試環境，禁止上傳或提交。以程序、執行緒、時間與提交編號比對事件，無法配對的畫面保留待驗。

使用 `.\tools\perf\compare-pixels.ps1 -Reference a.png -Actual b.png` 比對同尺寸、同位置、同內容的無損畫面裁切。任何 RGB 差異都會失敗。遇到遮罩或浮水印先移至無遮擋處重測。

報告格式第 2 版會逐輪列出 Cache，拒絕混用舊格式或不同快取條件。OpeningRedraws 計入移動前重畫第 1 行的次數。FirstMovementRow 和 FirstRequestToDrawMs 可用來查首次捲動延遲。DragPrompt 記錄提示起訖 UTC，Drag 的時間只描述整輪觀測到的位置變化。即使在提示前滾動過，也無從僅靠首列證實拖曳，因此手勢一律標成 Unverified，禁止用 Drag 搭配 -Baseline。另以操作錄影或人工核對在提示區間內按住、拖曳和放開的位置。

受測程式達到程序截止時間（124）或未完成記錄時，查看 failure.json 的模式、輪次、退出碼、原因及原始 log 位置。尚在執行就中止量測時，退出碼可能為空值。這些情況都不能用來比較版本。完整 300 幀且明確回報處理超支（1）的樣本仍可比較。

有效輪次全部收齊後先寫獨立的 report.json。指定 -Baseline 時，差值另存 comparison.json。若基準不相容則保留獨立報告，把原因另寫入 comparison-error.txt，該次比較失敗。基準檔請使用原始 report.json。

M2-B 使用 trace2，在原標頭尾端附上預讀記錄數。舊 trace1 只供無預讀的基準版本使用。每筆 prefetch 包含原請求送出時間、準備鄰列的耗時（ns）及 ready 或 cancelled。Read 計入讀取整個區塊的成本，預讀只處理已讀入資料。WithPrefetch 在 Work 上加回按送出時間配對的預讀，兩段工作可能與繪製重疊。SlowWithPrefetch 列出合計 ≥16 ms 的首列。PrefetchTotalMs 包含未配對項目。缺少記錄時拒絕樣本，UnpairedPrefetch 非零時 CallbackBudgetMet 為空值，須另查。

預設要求 trace2。必須重跑沒有預讀功能的舊版基準時，核對該版來源和 EXE 雜湊後才加 `-LegacyNoPrefetch`，該輪會標記 LegacyNoPrefetch。此選項只收 trace1，不適用於任何會做預讀的版本，包括曾經沿用 trace1 的開發中版本。一般版本比較可以直接使用已確認的舊基準報告。

M2-C 使用 trace3。標頭在 trace2 之後加上文字畫面筆數、其他 UI 重畫筆數、回退旗標及 displayed 筆數。每筆 paint 依序為請求送出、排入佇列、開始、結束時間（ns）、本次新畫的列數及 Present 編號。結束時間取自 WARP 完成事件，包含實際繪製與送畫，不能當成已顯示的時間。每筆 redraw 為沒有新頁面的 UI 重畫起訖。TextRebuilds 計入裝置遺失後的重建次數，正常應為 0。TextSurface 列出 WARP、Slint 或 SlintFallback（強制回退或執行中改由 Slint 畫文字列）。Text 計入 Work，TextQueue 為排隊時間，包含為避開合成器取用時刻、每個更新週期只送一頁而刻意等待的時間，UnshownRows 列出沒有對應文字畫面的首列，代表該次輸入在繪製前就被更新的頁面合併，另行列出而不計入單幀預算，造成的空檔仍計入長間隔，OverBudget 另列超過 2 ms 的其他 UI 重畫（OtherRedraw）與開檔首頁的準備、套用、繪製（OpeningWork）。所有 UI 工作達 8 ms 的項目列入 SlowUi，包含開檔首頁。每筆 displayed 為實際顯示的證據，依序為 Present 編號、顯示時的螢幕更新序號、時鐘讀值（ns）、該讀值比顯示晚幾個更新週期。來源為 DXGI `GetFrameStatistics`，由文字執行緒在等待下一頁時約每 0.2 ms 查詢一次，結束前再查一次。相鄰已顯示頁的週期數取更新序號差與時鐘差（四捨五入至整週期）的較大者，因為 VM 停頓時序號也會停。超過 1 即計入 DisplayLongIntervals。Bench 開檔後立即捲動，第一個間隔從首頁起算，OpeningDisplayed 為假時無法計算。其他模式開檔後會等待操作，改看 FirstRequestToDisplayMs，即第一次要求捲動到第一次顯示的時間。DisplayStalls 列出時鐘差 ≥50 ms 的首列與時間。DisplayMissedCycles 為長間隔多出的更新週期總數，DisplayMissedPercent 為其除以有效顯示間隔數 DisplayIntervals 的比例。UnobservedDisplayRows 列出沒有顯示紀錄的首列，可能是被下一頁取代或查詢沒趕上，不能直接當成漏幀。設定環境變數 `STRATAPAD_SLINT_TEXT=1` 可強制走 Slint 文字列，用來驗證回退路徑。

Bench 會在開檔前先查一次螢幕更新率，並把首屏文字留到結束才輸出。這兩項只存在於量測模式，合計曾在首次捲動前造成約 70 ms 停頓，舊報告的首次捲動間隔包含這段成本。

近乎閒置的 VM 會被宿主降速。固定 1 ms 的計算可能拉長到 10 ms 以上，喚醒也可能晚 10 ms 以上。比較版本時應交錯執行，所有輪次都要列出，禁止用背景負載改善成績。
