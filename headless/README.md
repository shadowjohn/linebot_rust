# LINE headless 試驗版（Windows）

Cargo 從 GitHub 取得固定的 line-rs 版本（`884203cb747193d83b476460a7a3a5e611f197bb`），不必另外 clone 到相鄰目錄。既有 GUI、派工服務、正式設定與排程均不變。
這是非官方 LINE 客戶端。只用隔離的通報帳號與測試群；上游警告桌面型 session
可能使登入同一帳號的 LINE 桌面客戶端登出。Windows 登出和 LINE 撤銷授權不同；
撤銷後不會自動重登或改走 GUI。

## 本機操作

先執行 `headless\build.bat`，把 `headless\target\release\linebot_headless.exe` 複製到 Git 和編譯輸出以外的私人資料夾。
將測試佇列的 `config.ini` 放在 EXE 同層。登入授權與工作紀錄也預設存在同層，不受 PowerShell 當前路徑影響。

在 EXE 所在資料夾開啟 PowerShell：

```powershell
$group = 'c00000000000000000000000000000000'   # 換成專用測試群的 LINE 群組 ID
$room = '測試群名稱'                          # 須與 LINE 完全一致
.\linebot_headless.exe login                  # 只在自己的終端機用手機掃 QR
.\linebot_headless.exe check $group $room
.\linebot_headless.exe read $group $room 5     # 無發送，最多 20 筆，只回傳文字
.\linebot_headless.exe once $group $room        # 只處理一輪；先確認是測試佇列
```

`config.ini` 沿用 `[Settings]` 區段、HTTPS `SERVICE_URL` 與測試專用 `BOT_TOKEN`；`login` 不需要 INI。
啟用長駐時將 `once` 改成 `run`；在同目錄建空的 `stop` 檔會在下一輪前結束，恢復前先移除 `stop`。
原本明確指定私人資料夾和 INI 路徑的指令仍可用，見 `--help`。同一資料夾只供同一個帳號及一個執行程序使用；不要將登入授權或設定放在 Git、共用或同步資料夾。

`login` 會在私人目錄產生或覆蓋暫存 `pic.png`，並印出路徑。保持終端機開著，在圖片檢視器打開後用手機 LINE 掃描；不要分享檔案。登入程序正常結束或逾時會嘗試移除；若強制關閉，請手動刪除殘留圖片。

## 不指定群組的 API 發訊

`CALLBACK_URL` 留空時，`listen` 不轉送收訊，但持續處理 API 工單。`run`（不帶參數）也可長駐發訊，`once`（不帶參數）只處理一輪；都需要 `SERVICE_URL`、`BOT_TOKEN` 與已授權的 session。
依工單 `room_name` 與已加入的一般群組或聊天室名稱精確比對；未找到或有重名時保留該工單，不廣播、不猜測。此模式不支援以私訊顯示名稱為目的地。

## 部署到另一台 Windows 主機

1. 將新版 `linebot_headless.exe` 放進正式機的私人部署資料夾。首次部署可用 `config.example.ini` 建立同層的 `config.ini`，再填入該機的 `SERVICE_URL` 和 `BOT_TOKEN`。更新時保留正式機既有的 `config.ini`、`session.json` 和 `jobs.jsonl`，不要搬用測試機的授權或工單紀錄。
2. 正式機尚未授權時，先在互動式 PowerShell 執行 `.\linebot_headless.exe login`。授權完成後，以同一 Windows 帳號執行 `.\linebot_headless.exe listen`。不帶私人資料夾參數時，程式讀取 EXE 同層的設定；指定資料夾時則讀取該資料夾的設定。
3. 若要處理派工發訊，將 `CALLBACK_URL` 留空或註解。勿讓 GUI 與 headless 同時取同一個佇列。

### 舊群純文字 fallback

程式預設不允許改用非端對端加密。若要保留舊群並允許純文字 fallback，在正式機實際讀取的 `config.ini` 的 `[Settings]` 區段加入：

```ini
ALLOW_NON_E2EE_TEXT_ROOM = *
```

`*` 適用所有已加入的一般群組；也可填單一 LINE 群名（精確比對）。留空或不填即關閉。範例設定已有 `*`，但只複製 EXE 不會更新正式機的設定。改完後重啟 `listen`，用一張新的純文字工單驗證。

此設定適用不指定群組的 API 發訊模式（`listen`、`run`、`once`）。一律先嘗試端對端加密；只有本次遇到 `E2eeUnsupported`，且 LINE 客戶端將該群判為一般模式，才再試一次非端對端加密發送。逾時、網路或授權錯誤不會觸發 fallback，舊工單也不會補發。私訊、舊式聊天室、圖片及影片不適用此 fallback；要求端對端加密的通報請保持關閉。

## 選填：新訊息 callback

填了 `CALLBACK_URL` 後，執行 `.\linebot_headless.exe listen`，不用群組參數或佇列 token。此模式監聽此專用帳號收到的新私訊、一般群組及聊天室事件，不含 OpenChat；留空時改處理 API 發訊工單，不轉送收訊。只用在已告知參與者且允許轉送的專用帳號。不補舊訊息；同層 `stop` 可停止。不要用個人 LINE 帳號。
全帳號模式的 JSON 新增 `chat_id` 與 `chat_type`（`direct`／`group`／`room`）；非群組時 `group_id` 是空字串，查不到名稱時 `room_name` 使用 `chat_id`。此模式不取發送工單。callback 未收到 2xx 時會印出錯誤，不保證補送；接收端自行用 `chat_id` 和 `message_id` 去重。

以下是舊的指定群組模式，仍相容：

在 `[Settings]` 加 `CALLBACK_URL = https://你的主機/接收路徑`。留空或不填就停用；只有 `run` 會推送，`once` 不推送。只設定你管理且群組成員允許接收訊息的 HTTPS 端點。

每次輪詢最多檢查近期 20 筆、僅推指定群及啟動後的新訊息，排除機器人自己的訊息。繁忙群組超過視窗上限可能漏訊；不補送停機期間或舊訊息。
POST JSON：`message_id`、`group_id`、`room_name`、`sender_id`（LINE ID，不是暱稱）、`created_ms`（Unix 毫秒）、`kind`（`text`／`image`／`audio`／`video`／`file`）、`text`（附件為 `null`）。不下載附件、不送原始 LINE 資料或 `BOT_TOKEN`。
接收端回 2xx 表示收妥；若未確認會在同一次執行的後續輪詢嘗試一樣的近期訊息。請以 `message_id` 或 `Idempotency-Key` 做冪等處理。`CALLBACK_URL` 不跟隨重新導向。

## 相容範圍

- 上游 `getWork`、`getFile`、`updateWorkStatus` 及資料欄位不變。沿用文字、
  JPG/PNG/GIF；影片、通用檔案與 OpenChat 發訊暫不支援。圖文同單會發圖片再發文字，LINE 內為兩則訊息，
  不是一筆原子交易。附件驗證不通回報 402。
- 發前記待核對，兩段都確定完成才記成功並回報 200。若送出結果不確定，該工單停止且不重送。
  若已記成功而回報失敗，重啟後遇同 ID 只補回報，不補發。不要刪紀錄重跑不確定的工單。
- `read` 不輪詢派工、不標記已讀、不下載附件、不保存對話；回傳時間和文字。
  帳號無權或缺少正常授權取得的加密金鑰時，不能讀取該內容。
- `session.json` 內含可用 session 與加密金鑰，等同憑證。QR、PIN、session
  不要截圖傳出。部署後遇授權失效，於手機 LINE 確認該登入裝置；不可複製 GUI 的 session。
- 已在實際 LINE 驗證舊群的一次性純文字測試；正式派工流程、圖片及 Windows 登出後執行需各自驗收。建議順序：專用帳號掃碼 →
  指定測試群驗證文字與圖片 → 由同一 Windows 執行帳號啟動「不論使用者登入與否都執行」
  的測試工作，真正登出 Windows 後用手機驗收一張測試工單，再考慮切正式佇列。


## 正式機排程與發送紀錄

以工作排程器執行 `linebot_headless.exe listen` 時可使用 LocalSystem（SYSTEM）。程式依 EXE 同層（或指定的私人目錄）取得設定與已授權 session，須確保執行帳號能讀取設定、讀寫狀態，且不開第二個 listener。初次 QR 授權仍在可見的本機工作階段完成。Rust listener 不處理 `restart.txt`；若編排外部重啟監控，先驗證有程序接手再更新。

派工模式把工單編號、UTC Unix 秒、少量階段碼寫到 `listen.log`，不記錄訊息、房名、網址、金鑰、token 或回報內容。每次寫完立即關檔，1 MiB 輪替，只保留一份 `listen.log.1`。例如 `stage=attachment result=download_failed` 是附件下載失敗，`stage=image result=timeout` 是 LINE 圖片發送逾時，`stage=report result=not_confirmed` 是 SystemReport 未確認回報。診斷不改變佇列的防重送機制。
