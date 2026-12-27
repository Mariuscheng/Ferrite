# Ferrite v2 — 個人通用型本機 AI Harness 系統架構設計文件

> **版本**：v2.2 Finalized Spec（定案版：Windows 優先 + DeepSeek / Ollama 雙模型協作 + 全文件與本地修圖）  
> **定位**：100% 本機優先（Local-First）、開源、多模態（PDF/Office 文件 / 本地修圖 / 程式碼 / `mermaid.js` 圖表）、以**極致低 Token 消耗**為核心約束的個人 AI Agent Harness。  
> **架構選型結論**：**Tauri v2 獨立桌面應用（Rust 核心引擎 In-Process + TypeScript UI 含 `mermaid.js`）+ 同核心 CLI 工具**，原始碼開源於 GitHub，首版聚焦 **Windows x64** 透過 GitHub Actions 自動打包至 **GitHub Releases**。

---

## 1. 專案願景與重構目標

現有的 Ferrite (v0.1) 是一個綁定於 VS Code 的 AI 程式碼側邊欄擴充（Rust Sidecar + VS Code TypeScript Webview）。本次重構將**徹底脫離 VS Code**，轉型為可獨立安裝於本機的**開源個人通用 Harness**：

1. **獨立本機執行（Local-First Standalone）**：雙擊即可啟動的輕量級原生桌面軟體（預計安裝檔 ~10–20 MB），同時提供同核心 CLI；支援任意本機資料夾作為工作區，搭配 Ollama 時甚至可全離線運行。
2. **三域原生能力**：
   - **程式碼（Code）**：AST 語意導覽、精準 Diff/Patch、編譯與測試驗證。
   - **任何文件（Documents）**：建立與局部改寫 Markdown、PDF、DOCX、XLSX、PPTX、CSV、JSON/YAML。
   - **圖片與圖表（Images & Diagrams）**：圖片分析（VLM）、本地確定性處理（裁切、縮放、合成、轉檔、壓縮、標註）、`mermaid.js` 向量圖表生成與匯出、AI 生圖／局部重繪。
3. **Token 經濟學優先（Token-First Design）**：將 Token 當作一等公民資源進行預算控管、快取、漸進式揭露與本地卸載，目標較傳統對話式 Agent 減少 **60%–85%** 的 Token 消耗。
4. **GitHub 開源與 Release 就緒**：金鑰零落盤至工作區（改用系統 Keychain）、結構清晰的 Monorepo、一鍵打 Tag 自動建置 Windows / macOS / Linux 安裝檔與免安裝版至 GitHub Releases。

---

## 2. 現有架構診斷（Ferrite v0.1 盤點）

針對現有程式碼盤點出的核心瓶頸與重構切入點：

| 模組（現有檔案） | 現況問題 | 重構處理方式 |
|---|---|---|
| `vscode-ext/` & `webview/` | 強耦合 VS Code API（`vscode.window`、`TextDocumentContentProvider`），且前端為無型別 Vanilla JS。 | **完全移除 VS Code 依賴**，重寫為獨立 TypeScript + Vite 前端，由 Tauri v2 承載。 |
| `src/main.rs` & `src/rpc.rs` | 1. 需額外管理 Sidecar 子行程與 stdio JSON-RPC。<br>2. 主迴圈同步讀 stdin 並鎖住整個 `RpcHandler`，導致串流期間 `stopGeneration` 被阻塞。 | 桌面版改採 **Tauri v2 In-Process Rust**（零 Sidecar 啟動失敗風險），引入 `tokio_util::sync::CancellationToken` 與 Per-Session 非同步 Actor。 |
| `src/context.rs` | 1. 啟用 native tool calls 時仍把 12 個工具完整說明重複塞進 System Prompt。<br>2. 建立 Session 時一口氣塞入最多 200 個檔案樹條目。 | 徹底移除重複工具描述，改採**按需工具群組 + 漸進式探索**。 |
| `src/tools/file_ops.rs` | `read_file`、`search_files`、`list_files` 皆無預設行數／位元組上限。 | 加入硬上限、分頁與大型輸出 **Blob 化**機制。 |
| `src/session.rs` | 僅以 `MAX_MESSAGE_COUNT = 51` 做線性 FIFO 刪除，無 Token 預算與摘要壓縮。 | 升級為 **SQLite + Token Governor**（過期工具輸出摺疊 + 達預算門檻滾動摘要）。 |
| `src/providers/` | `ChatMessage.content` 僅支援純字串 `String`；無 Prompt Caching；Anthropic / OpenAI 串流仍為 fallback。 | 升級多模態 `Vec<ContentBlock>`、真正 SSE 串流與 Prompt Caching 斷點。 |
| `src/tools/diff_ops.rs` | 使用 `.ferrite-bak` 直接散落在使用者工作區中，會汙染使用者的 Git 倉庫。 | 改存於本機 AppData 的 **Shadow Snapshot** 目錄，工作區保持 100% 乾淨。 |

---

## 3. 技術棧選型決策：SDL3 vs TypeScript vs Tauri v2 混合架構

| 評估維度 | 方案 A：Tauri v2（Rust 核心 + TypeScript UI，**最終選型**） | 方案 B：純 TypeScript（Electron） | 方案 C：SDL3（Rust/C++ + ImGui/自繪） |
|---|---|---|---|
| **GitHub Release 檔案體積** | **極小（~10–20 MB）**：複用系統原生 WebView（Windows WebView2 / macOS WKWebView / Linux WebKitGTK）。 | **龐大（~120–200 MB）**：每次 Release 都得內嵌整套 Chromium + Node。 | **極小（~5–15 MB）**。 |
| **文件、圖片與 `mermaid.js` 預覽** | **極佳**：原生支援 `mermaid.js`、Markdown、PDF、SVG、高解析圖片對比、表格、Diff。 | **極佳**。 | **極差**：無法直接跑 `mermaid.js`，需從零刻排版／PDF／Diff 元件。 |
| **中文輸入法（IME）與編輯體驗** | **開箱即用**：完整支援繁中／廣東話 IME、剪貼簿、拖放檔案。 | **開箱即用**。 | **高維護成本**：SDL3 為底層視窗／GPU 層，IME 候選窗與選字極易出 Bug。 |
| **本地效能與現有資產重用** | **極佳**：直接連結現有 Rust 程式碼（AST、搜尋、圖片／Office 處理、低記憶體）。 | **中低**：需放棄現有 Rust 引擎全數重寫，記憶體佔用高。 | **中**：保留 Rust 核心，但 UI 開發效率極低。 |
| **Release 自動化成熟度** | **極佳**：官方 `tauri-action` 一鍵產出 MSI / NSIS / DMG / AppImage / DEB 並支援 GitHub Releases 自動更新。 | **佳**（`electron-builder`）。 | **普通**：跨平台打包與字體／依賴處理繁瑣。 |

> **結論**：脫離 VS Code 改做獨立本機開源軟體後，**Tauri v2（Rust In-Process 核心 + TypeScript UI）** 是唯一同時兼顧「極小 Release 體積、原生系統效能、完美支援 `mermaid.js` / 文件 / 圖片預覽與中文 IME、又能直接重用現有 Rust 資產」的最佳解。

---

## 4. 目標系統分層架構

```mermaid
flowchart TB
    subgraph Presentation["Layer 1: 本機表現層"]
        DesktopUI["Tauri v2 Desktop UI (TypeScript + Vite)\nMarkdown / Diff / Mermaid.js / 圖片對比 / 文件預覽 / Token 儀表板"]
        CLI["ferrite-cli (獨立終端機執行檔)\n批次任務 / 腳本自動化 / Headless 模式"]
    end

    subgraph IPC["Layer 2: 進程內橋接層 (零 Sidecar 開銷)"]
        Bridge["Tauri Commands + Typed IPC Channel (串流 & 事件)\nCancellationToken 即時中斷 / ts-rs 自動型別同步"]
    end

    subgraph Core["Layer 3: Harness 編排核心 (ferrite-core / Rust)"]
        Router["Task & Model Router\n(快模型探索 / 主模型修改)"]
        Governor["Token Governor & Context Compiler\n(預算控管 / 快取前綴 / 輸出摺疊 / 滾動壓縮)"]
        Loop["Agent Execution Loop\n(Per-Session Actor + 隔離 Sub-Agent)"]
        State["Local State & Security\n(SQLite / Blob Store / Shadow Snapshot / OS Keychain)"]
    end

    subgraph Engines["Layer 4: 統一能力引擎 (Local Workers & Tools)"]
        CodeEng["Code Engine\nTree-sitter AST / Ignore-aware Search / Patch / Command"]
        DocEng["Document Engine\nMD / PDF / Typst / DOCX / XLSX / PPTX 結構化讀寫"]
        ImgEng["Image & Diagram Engine\n本地處理 / VLM 降採樣 / Mermaid→SVG→PNG / AI 生圖"]
        MCP["MCP Client Bridge\n(可選：按需延遲載入外部工具)"]
    end

    subgraph Providers["Layer 5: 模型供應商與雙模型路由層 (ferrite-providers)"]
        P_DS["DeepSeek (主力引擎)\nContext Cache on Disk / Reasoning / Native Tools"]
        P_Loc["Ollama (本機零成本引擎)\n原生 Tool Call / 本地 VLM 視覺橋接 / 摘要壓縮 / 全離線"]
        P_Ext["OpenAI-Compat / Anthropic / Gemini\n(可擴充介面，供開源社群按需啟用)"]
    end

    DesktopUI --> Bridge
    Bridge --> Core
    CLI --> Core
    Loop --> Governor
    Loop --> Router
    Loop --> State
    Loop --> Engines
    Router --> Providers
    Governor --> Providers
```

---

## 5. 核心設計：極致低 Token 消耗架構（Token Economy）

每一次 LLM 呼叫都必須經過 **Token Governor（Token 治理引擎）** 的七層節流管線：

```mermaid
flowchart LR
    A["使用者請求 / 工具回傳"] --> B["1. 本地確定性卸載\n(能本地算就不問 LLM)"]
    B --> C["2. 漸進式揭露讀取\n(先看大綱/目錄/Metadata)"]
    C --> D["3. 大型輸出 Blob 化\n(超過門檻改存 Handle + 摘要)"]
    D --> E["4. 歷史輸出自動摺疊\n(舊工具結果壓為 1 行墓碑)"]
    E --> F["5. 穩定前綴與 Prompt Cache\n(系統提示與工具不重複、不抖動)"]
    F --> G["6. 模型分層與 Sub-Agent\n(便宜模型做噪音探索)"]
    G --> H["7. Token 預算壓縮\n(達 75% 門檻滾動摘要)"]
```

### 5.1 七大節流機制明細

1. **DeepSeek Context Caching 穩定前綴架構（立降 70%–90% 重複 Input 費用）**
   - 將 Prompt 嚴格切分為：**[完全靜態區]**（核心規則 + 啟用中的工具 Schema）→ **[工作區指紋區]**（精簡摘要，僅變更時更新）→ **[Append-Only 動態區]**（對話與工具結果）。
   - **徹底移除重複工具描述**：支援原生 `tools` API 時，System Prompt 不再重複列出工具參數。
   - **針對 DeepSeek 硬碟快取最佳化**：確保前綴位元組嚴格一致（絕不在前綴插入動態時間戳或變動檔案清單），並即時解析回傳的 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` 呈現於 UI 儀表板。

2. **工具群組按需載入（Lazy Tool Groups）**
   - 工具拆分為：`core`（永遠載入，僅 5–6 個核心工具）、`code`、`document`、`image`、`mcp`。
   - 依任務需求動態掛載對應群組（或由極輕量的 `enable_toolset` 工具開啟），避免每次請求都附帶 30+ 個工具的龐大 JSON Schema。

3. **三域漸進式揭露（Progressive Disclosure）**
   - **程式碼**：先 `code_outline`（透過 `tree-sitter` 僅輸出函式／Struct／類別簽名與行號，Token 數僅為整檔的 5%–10%）→ 再 `read_range` 精準讀取目標區段（預設硬上限 250 行 / 16KB）。
   - **文件**：先 `doc_inspect`（PDF 頁數與目錄、DOCX 標題樹、XLSX 工作表名與表頭前 5 列、PPTX 投影片標題清單）→ 再 `doc_read_section` 僅讀取目標頁碼／章節／儲存格範圍。
   - **圖片**：先 `image_inspect`（本地解析解析度、格式、色彩空間、EXIF、主色盤，0 Token）→ 若需讀懂圖片內容，透過 **Ollama 本地 VLM 視覺橋接**（縮放至 ≤ 768px/1024px 分析，0 雲端 Token）產出精簡文字描述交給 DeepSeek 決策。

4. **確定性任務本地卸載（Local Deterministic Offloading）**
   - LLM 負責**決策與寫作**，不負責**搬運資料**。
   - 圖片裁切／縮放／壓縮／轉檔／浮水印／拼圖、PDF 合併拆頁、Excel 公式與排序、JSON/YAML 局部欄位修改、程式碼格式化 → 全部由 Rust 本地執行，LLM 只需輸出幾十個 Token 的工具參數。
   - **Diagram-as-Code（`mermaid.js` 優先）**：需要流程圖、架構圖、時序圖、ER 圖時，讓 LLM 輸出精簡 Mermaid 語法（~50–200 Tokens，遠低於手寫 SVG 的 1,000–5,000 Tokens，且中文標籤 100% 準確），由前端 `mermaid.js` 即時渲染並可匯出 SVG／PNG 嵌入各類文件。

5. **工具輸出 Blob 化與過期摺疊（Blob Offloading & Ephemeral Pruning）**
   - 任何工具輸出超過門檻（如 `> 4 KB` 或 `> 120 行`）：原文存入本機 AppData 的 Blob Store，僅將「頭尾預覽 + 統計 + `@blob:<id>`」送入對話；需要細節時以 `read_blob(id, offset, limit)` 補讀。
   - 超過 $N$ 輪對話（預設 3 輪）之前的唯讀工具輸出，在送出 API 前於 Context Compiler 自動摺疊為單行墓碑：
     `[Collapsed: read_file src/agent.rs (lines 1-250) — hash:8f2a, re-read if needed]`
   - 原始對話完整保存於 SQLite，僅在「編譯模型輸入」時做非破壞性投影。

6. **精準結構化編輯（Structural & Patch-First Editing）**
   - **程式碼**：優先 `edit_blocks`（批次多區塊精準替換）或 `apply_patch`，禁止改寫既有檔案時輸出整檔。
   - **文件**：Markdown 依 Heading 節點更新；DOCX / PPTX 採 OOXML 結構化段落／投影片操作（不暴露原始 XML）；XLSX / CSV 依 `sheet!A1:D10` 儲存格級 Patch；PDF 採 Markdown / Typst 模板生成與局部改寫再編譯。

7. **DeepSeek + Ollama 雙模型協作與上下文隔離（Dual-Model Synergy）**
   - **主模型（DeepSeek：`deepseek-chat` / `deepseek-reasoner`）**：專注於高難度規劃、程式碼重構、長文件寫作與工具編排，並吃滿 Context Cache 折扣。
   - **本機輔助模型（Ollama — \$0 API 費用）**：承擔三項高耗 Token 或多模態工作：
     1. **本地視覺橋接（Local Vision Bridge）**：補足 DeepSeek 文字 API 無原生徒圖分析的缺口——當使用者拖入圖片或掃描版 PDF 時，由本機 Ollama VLM（如 `qwen2.5vl` / `gemma3` / `minicpm-v`）分析圖片並輸出精煉結構化描述給 DeepSeek。
     2. **零成本摘要與探索 Sub-Agent**：將冗長編譯 Log、多檔翻找或超過 Token 預算的歷史對話，交由本機 Ollama（如 `qwen2.5-coder` / `qwen3`）在獨立短期 Context 中濃縮為 200–500 Tokens 結論再回傳主對話。
     3. **全離線備援模式**：一鍵切換為純 Ollama（支援新版原生 Tool Calls，舊模型自動降級 XML 解析），無網路亦可工作。
   - **Token Telemetry 儀表板**：每次 API 回傳的 `prompt_tokens`、`prompt_cache_hit_tokens`、`completion_tokens` 與估算費用寫入 SQLite 並即時顯示於 UI 狀態列。

---

## 6. 核心能力引擎設計

### 6.1 程式碼引擎 (`ferrite-tools-code`)
- **探索**：`repo_map`（專案架構索引）、`code_outline`（`tree-sitter` 多語言符號大綱）、`search_text`（`ignore` + `regex`，遵守 `.gitignore` 並設結果上限）。
- **編輯**：`read_range`、`edit_blocks`（批次多處替換）、`apply_patch`（統一 diff 並整合 Shadow Snapshot）。
- **驗證**：`run_command`（非同步串流輸出 + 自動截斷重複 log + 可即時中斷）、`run_validation`。

### 6.2 文件引擎 (`ferrite-tools-doc`)
統一將各類文件抽象為**文件結構樹（Document IR）**，完整覆蓋 **PDF / DOCX / XLSX / PPTX / Markdown**：
- **Markdown / Plain Text / JSON / YAML**：原生讀寫 + Heading / JSONPath 局部更新。
- **DOCX（Word）**：
  - 讀取／局部改寫：使用 `zip` + `quick-xml` 解析 `word/document.xml`，以「章節標題／段落索引／表格列」為單位精準讀寫，保留原檔字體與版面樣式且**絕不將原始 XML 丟給 LLM**。
  - 新建文件：`docx-rs` 建立含標題階層、表格、內嵌圖片（含 Mermaid 匯出圖）的標準 `.docx`。
- **XLSX（Excel）與 CSV**：
  - 讀取：`calamine` 快速取得工作表清單、表頭與指定儲存格範圍（`sheet!A1:F30`）。
  - 建立／改寫：`umya-spreadsheet`（支援讀取現有 `.xlsx` 並做儲存格／公式／樣式級 Patch 後存檔）搭配 `rust_xlsxwriter`（高效能新建大型試算表）。
- **PPTX（PowerPoint）**：
  - 讀取／局部改寫：透過 `zip` + `quick-xml` 實作投影片級（Slide Index）檢視與文字／備忘錄／圖片替換，支援套用現有簡報範本新增投影片。
- **PDF**：
  - 讀取與操作：`pdf-extract` / `lopdf` 進行分頁文字抽取、合併、拆頁、重排頁碼與表單讀取；遇到掃描版或複雜圖表頁時轉圖交由 Ollama 本地 VLM 讀取。
  - 建立／改寫：主推 **Markdown / Typst → PDF** 管線（內嵌 Rust `typst` 編譯或呼叫本機模板，語法極省 Token、支援中文字體與 `mermaid.js` 轉出的高解析圖表，改稿只需局部 Diff 後重編譯）。

### 6.3 本地修圖與圖片引擎 (`ferrite-tools-image`)
以**純 Rust 本地確定性修圖（0 Token 重繪、毫秒級回應、支援批次處理）**為核心：
1. **本地檢視與無損資訊（`image_inspect`）**：
   - 使用 `image` + `kamadak-exif` 讀取寬高、格式、色深、DPI、檔案大小、EXIF 與主要色盤（0 LLM Token）。
2. **本地確定性修圖管線（核心重點）**：
   - 基於 Rust `image`、`imageproc`、`resvg`、`ab_glyph` 打造高效率本機修圖工具集：
     - **幾何與裁切**：`image_resize`（Lanczos3 高品質縮放／指定寬高或百分比）、`image_crop`（座標或比例裁切）、`image_transform`（旋轉／翻轉／留白補邊）。
     - **色彩與濾鏡**：`image_adjust`（亮度、對比、色相、飽和度、灰階、高斯模糊、銳化、反相）。
     - **合成與標註**：`image_composite`（多圖疊合、浮水印、橫向／直向拼圖）、`image_annotate`（繪製紅框、箭頭、馬賽克遮蔽與中文字標註）。
     - **轉檔、壓縮與批次**：`image_convert`（PNG / JPG / WebP / BMP / ICO 互轉與壓縮率控管）、`image_batch`（單次工具呼叫對整個資料夾套用一連串修圖步驟 Pipeline，極致省 Token）、`svg_to_png`（將 `mermaid.js` 或 LLM 寫的精簡 SVG 光柵化為高 DPI PNG）。
3. **本機視覺理解橋接（Local Vision Bridge）**：
   - 當修圖前需要「看懂圖片內容」（例如找座標、讀截圖文字、判斷主體位置），自動透過本機 **Ollama VLM** 進行低解析預覽或局部裁切細看（\$0 雲端 Token），再將結果交由 DeepSeek 規劃修圖步驟。
4. **AI 生圖／擴展介面（選配預留）**：
   - 保留可選 `ImageProvider` trait（未來可插接 ComfyUI / OpenAI 等），不在首版作為必要依賴。

### 6.4 圖表渲染與輸出管線（`mermaid.js` 整合）
將 `mermaid.js` 納入 TypeScript UI（`packages/ui`）並與文件／圖片引擎連動：
- **離線本機打包**：透過 npm 打包進前端資產（完全不依賴 CDN），符合 Tauri CSP 並支援離線運作。
- **XSS 防護**：強制設定 `mermaid.initialize({ startOnLoad: false, securityLevel: 'strict' })`。
- **串流防閃爍策略**：串流期間先以程式碼區塊顯示；偵測到閉合圍欄 ` ``` ` 後再執行 `mermaid.parse()` 驗證並呼叫 `mermaid.render()`，語法有誤時平滑降級顯示原始碼與錯誤訊息（支援一鍵讓 Agent 修正）。
- **互動與跨引擎匯出**：自動同步深／淺色主題、支援 Pan & Zoom、一鍵匯出 SVG 或透過 Rust `resvg` 轉成高 DPI PNG，直接嵌入 Markdown / PDF / DOCX / PPTX。

---

## 7. 本機資料佈局、安全與非同步串流

### 7.1 非同步串流與即時取消（In-Process Tauri IPC）

```mermaid
sequenceDiagram
    participant UI as Tauri Desktop UI (TS + Mermaid.js)
    participant IPC as Tauri Command / Channel (Rust)
    participant Gov as Token Governor
    participant Eng as Tool Engines (Code/Doc/Image)
    participant LLM as AI Provider (SSE + Cache)

    UI->>IPC: invoke("send_message", { sessionId, prompt, attachments, channel })
    IPC->>Gov: compile_context(session, budget)
    Gov-->>Gov: 1. 摺疊過期工具輸出<br/>2. 縮放圖片附件<br/>3. 鎖定 Cache Prefix
    Gov->>LLM: Streaming Request (Native Tools + Cache Breakpoints)
    loop 串流與工具迴圈
        LLM-->>UI: Channel Event: StreamDelta (text / reasoning)
        LLM->>IPC: native tool_call (e.g. doc_inspect / image_crop)
        IPC->>Eng: execute(tool, args)
        Eng-->>Gov: raw result (超限則存入 Blob Store)
        Gov-->>UI: Channel Event: ToolResult + TokenUsage
    end
    Note over UI,IPC: 使用者點擊停止 → invoke("cancel_turn", { sessionId }) 立即觸發 CancellationToken
    IPC-->>UI: Channel Event: TurnComplete (含本輪 Token 與快取節省統計)
```

### 7.2 本機資料與開源安全設計（GitHub 公開程式碼安全基線）
1. **API Key 零明文落盤**：
   - 使用 Rust `keyring` crate 將各 Provider API Key 存於作業系統原生憑證管理員（Windows Credential Manager / macOS Keychain / Linux Secret Service）。
   - 設定檔僅存非機密參數（Provider 名稱、模型、溫度、Token 預算上限），絕不寫入專案工作區。
2. **本機資料目錄（OS 標準路徑，完全不汙染使用者專案）**：
   ```text
   <AppData>/ferrite/             # Windows: %APPDATA%\ferrite\  |  macOS: ~/Library/Application Support/ferrite/
   ├── config.toml                # 非敏感設定（模型、預算、預設工具群組、主題）
   ├── ferrite.db                 # SQLite（Sessions、Messages、Token Telemetry、工作區清單）
   ├── blobs/                     # Content-Addressable Blob Store（大型工具輸出與圖片暫存，自動 TTL 清理）
   └── snapshots/                 # Shadow Snapshots（修改前備份，支援一鍵原子還原，取代 .ferrite-bak）
   ```
3. **工作區沙盒與分級權限閘門**：
   - 使用者可於介面選擇一或多個本機資料夾作為 Workspace，所有檔案／文件／圖片工具均強制路徑規範化與邊界檢查。
   - 權限分為三級：`ReadOnly`（自動放行）、`WorkspaceWrite`（自動建立 Snapshot + 可選即時套用或預覽確認）、`Shell / Delete / External`（依指令白名單放行或彈出確認視窗）。

---

## 8. GitHub 開源與 Release 發布架構

### 8.1 目標倉庫目錄結構（Cargo Workspace + Tauri v2）

```text
ferrite/
├── .github/
│   └── workflows/
│       ├── ci.yml                  # PR / Push 自動執行 cargo test、clippy、tsc、vite build
│       └── release.yml             # 推送 tag (v*) 自動跨平台建置並上傳至 GitHub Releases
├── Cargo.toml                      # Rust Workspace Root
├── LICENSE                         # MIT License
├── README.md                       # 專案介紹、截圖、下載連結（指向 GitHub Releases）
├── crates/
│   ├── ferrite-protocol/           # 共享型別：IPC 指令、多模態 ContentBlock、事件（ts-rs 自動產出 TS）
│   ├── ferrite-providers/          # Anthropic / OpenAI / DeepSeek / Gemini / Ollama（SSE + Cache + Vision）
│   ├── ferrite-core/               # Agent Loop、Token Governor、SQLite、Blob Store、Shadow Snapshot、Keychain
│   ├── ferrite-tools-code/         # Tree-sitter AST、Ignore-aware Search、Patch/Diff、Command Runner
│   ├── ferrite-tools-doc/          # Markdown、DOCX、XLSX、PPTX、PDF、Typst 結構化讀寫
│   ├── ferrite-tools-image/        # 本地圖片處理、VLM 降採樣、resvg、AI 生圖介面
│   └── ferrite-cli/                # 獨立命令列工具（共用 ferrite-core，適合自動化與無頭環境）
├── apps/
│   └── desktop/                    # Tauri v2 桌面應用
│       ├── src-tauri/              # Tauri Rust 殼層（直接連結 ferrite-core，處理視窗、拖放、Updater）
│       └── src/                    # TypeScript + Vite 前端（聊天、Mermaid.js、Diff、圖片與文件預覽、Token 儀表板）
│           └── generated/          # 由 ts-rs 自動生成的協定型別
├── docs/
│   └── ARCHITECTURE.md             # 本架構設計文件
└── tests/                          # 跨模組整合測試 + Token 消耗基準測試（Token Benchmark Suite）
```

### 8.2 GitHub Releases 發布管線設計（首版聚焦 Windows x64）

```mermaid
flowchart LR
    Tag["git tag v0.2.0 && git push --tags"] --> GHA["GitHub Actions (windows-latest)\ntauri-apps/tauri-action"]
    GHA --> NSIS["Windows 安裝版\nFerrite_x64-setup.exe (NSIS) + .msi"]
    GHA --> Port["Windows 免安裝版\nFerrite_x64_portable.zip"]
    GHA --> CLI_Bin["ferrite-cli_windows_x64.zip\n+ SHA256SUMS.txt"]
    NSIS & Port & CLI_Bin --> Rel["GitHub Release (Draft → Publish)\n自動產出 Changelog + latest.json"]
```

- **Windows 優先，跨平台無痛預留**：
  - 首版 `.github/workflows/release.yml` 聚焦 `windows-latest`（建置快、除錯快、零跨平台 CI 維護成本），但 Rust 核心與 Tauri 前端維持 100% 跨平台相容（路徑、換行、Keychain 皆走標準抽象），未來只需在 Matrix 增加 `macos-latest` / `ubuntu-latest` 即可發布三平台。
- **使用者下載即用（Windows）**：
  - 提供 **NSIS `.exe` 安裝檔**、**`.msi` 封裝** 與 **Portable `.zip` 免安裝綠色版**，自動使用 Windows 10/11 內建 WebView2（無須另外裝環境），並附帶 `SHA256SUMS.txt`。
  - Windows 預設命令執行器同時支援 `PowerShell (pwsh / powershell)` 與 `cmd.exe`（可於設定切換，預設優先處理 UTF-8 輸出避免中文亂碼）。
  - 選配 `tauri-plugin-updater`：App 啟動時可選檢查 GitHub Releases `latest.json` 並提示一鍵更新。
- **開源品質閘門（`ci.yml`）**：每個 Commit / PR 在 `windows-latest` 自動驗證 `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test`、`npm run typecheck` 與前端打包。

---

## 9. 分階段重構路線圖（Phased Roadmap）

採 **4 階段漸進重構**，確保每個里程碑都能編譯、測試並產出可運行的版本：

### Phase 0：解耦準備與 Token 基準線（1 週）
- 建立 **Token Telemetry** 紀錄每次請求的 `input / cached / output tokens` 與工具輸出大小。
- 立即落地高回報低風險的減 Token 修正：
  1. 移除 native tool calls 時 System Prompt 內的重複工具定義。
  2. 為 `read_file`、`search_files`、`list_files` 加上硬輸出上限與截斷提示。
- 轉換為 Cargo Workspace 骨架並移除舊 `vscode-ext/` 與 `vsce` 打包腳本（或先封存至 git tag `v0.1-vscode-archive`）。

### Phase 1：Core Engine 與 Token Governor（2 週）
- 拆分 `ferrite-protocol`、`ferrite-providers`、`ferrite-core`。
- 升級 `ChatMessage` 為多模態 `Vec<ContentBlock>`，補齊真正的 SSE 串流與 Prompt Caching 斷點。
- 實作 `TokenGovernor`（Blob Store、過期工具輸出摺疊、Token 預算滾動壓縮）與 `CancellationToken` 即時中斷。
- Session 遷移至 SQLite、備份遷移至 AppData Shadow Snapshot、API Key 遷移至系統 Keychain。
- 產出第一版可用的 `ferrite-cli` 驗證核心流程。

### Phase 2：三大能力引擎（2–3 週）
- **Code Engine**：整合 `tree-sitter` 實作 `code_outline`，升級遵守 `.gitignore` 的高速搜尋與安全指令執行器。
- **Document Engine**：依優先順序實作 Markdown 節點編輯 → XLSX/CSV → DOCX/PPTX → PDF 讀取與 Typst 生成。
- **Image Engine**：本地確定性處理管線（`image` / `resvg`）+ VLM 自適應降採樣 + AI 生圖／修圖介面。
- 導入 **Lazy Tool Groups** 與 **Exploration Sub-Agent**（低成本模型路由）。

### Phase 3：Tauri v2 獨立桌面 App 與 `mermaid.js`（2 週）
- 初始化 `apps/desktop`（Tauri v2 + TypeScript + Vite），透過 `ts-rs` 自動同步 Rust/TS 型別。
- 實作核心 UI：
  - 多工作區管理、拖放檔案／圖片、對話串流與一鍵中斷。
  - **`mermaid.js` 互動圖表渲染（Strict XSS、串流防閃爍、縮放拖曳、一鍵匯出 SVG/PNG）**。
  - 多模態預覽面板（圖片前後對比 Slider、PDF/表格/Markdown 預覽、並排程式碼 Diff）。
  - 即時 Token 消耗與 Prompt Cache 節省儀表板、Shadow Snapshot 一鍵回滾時間軸。

### Phase 4：Windows GitHub Releases 自動化與 Token 基準測試（1 週）
- 設定 `.github/workflows/ci.yml` 與 `release.yml`（聚焦 `windows-latest` 自動建置 NSIS `.exe` / `.msi` / Portable `.zip` / `ferrite-cli.exe` + `SHA256SUMS.txt` 至 GitHub Releases）。
- 補齊開源文件（`README.md`、Windows 權限與隱私說明、`CONTRIBUTING.md`）。
- 建立自動化 **Token Benchmark Suite**，量化驗證重構前後的 DeepSeek Token 消耗與 Cache 命中率。

---

## 10. 已定案架構規格摘要（Ready for Phase 0）

| 項目 | 定案內容 |
|---|---|
| **執行形態與技術棧** | 獨立本機桌面 App（**Tauri v2**：In-Process Rust 核心 + TypeScript/Vite UI + `mermaid.js`）+ 同核心 `ferrite-cli` |
| **首版發布平台** | **Windows x64**（GitHub Releases：NSIS `.exe` / `.msi` / Portable `.zip` / `SHA256SUMS.txt`），架構保持跨平台相容 |
| **三大能力範圍** | **程式碼**（AST + Patch + UTF-8 Shell）、**全文件**（MD / PDF / DOCX / XLSX / PPTX + Typst）、**本地修圖**（純 Rust 確定性修圖與批次 Pipeline + `mermaid.js` 向量圖匯出） |
| **主力模型策略** | **DeepSeek**（主力推理與編排 + Context Caching 最佳化）+ **Ollama**（原生 Tool Call + 本機 \$0 VLM 視覺橋接 + 零成本摘要與離線模式） |
| **開源安全基線** | Windows Credential Manager（`keyring`）存金鑰、`%APPDATA%\ferrite\` 存 SQLite / Blob / Shadow Snapshot、工作區零汙染 |
