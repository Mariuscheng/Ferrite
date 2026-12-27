# 🧲 Ferrite v2

> **本機優先（Local-First）、開源、極致低 Token 消耗的個人通用型 AI Harness（Windows x64）**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE.md)
[![Platform: Windows x64](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](https://github.com/Mariuscheng/Ferrite/releases)
[![Built with Rust & Tauri v2](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Tauri%20v2-orange.svg)](docs/ARCHITECTURE.md)

Ferrite v2 是一個獨立安裝於本機的 **Tauri v2（Rust In-Process 核心 + TypeScript UI + 離線 `mermaid.js`）** 桌面應用與 CLI 工具，專為「**建立與改寫程式碼、PDF / Office 文件、本地修圖與圖表**」打造，並以 **DeepSeek Context Caching + Ollama 本機零成本輔助**為核心，將整體 Token 消耗壓低至傳統作法的 **13%**（實測 **-87.0%**）。

---

## 系統架構一覽

```mermaid
flowchart TB
    UI["Tauri v2 Windows 桌面 UI (TypeScript + Vite + 離線 mermaid.js)"]
    CLI["ferrite-cli (status / inspect / snapshots / bench / async rpc)"]

    subgraph Core["ferrite-core (In-Process Rust，無 Sidecar 開銷)"]
        Gov["Token Governor\n(Blob 卸載 / 歷史摺疊 / 預算壓縮 / Cache 鎖定)"]
        State["本機儲存\n(SQLite / AppData Shadow Snapshot / Windows 憑證管理員)"]
    end

    subgraph Engines["三大能力引擎 (Lazy Tool Groups 按需載入)"]
        Code["ferrite-tools-code\ntree-sitter 大綱 / repo_map / Diff / Shell"]
        Doc["ferrite-tools-doc\nMD / PDF / DOCX / XLSX / PPTX / CSV"]
        Img["ferrite-tools-image\n純 Rust 本地修圖 / resvg SVG→PNG / Ollama VLM"]
    end

    subgraph Models["雙模型協作"]
        DS["DeepSeek (主力推理 + Context Cache)"]
        OL["Ollama (本機 $0 VLM 視覺橋接 / 原生工具 / 全離線)"]
    end

    UI --> Core
    CLI --> Core
    Core --> Engines
    Core --> Models
```

完整系統設計與重構規格請參閱：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

---

## 核心特色

- 🧠 **Token Economy 治理引擎（Token Governor）**：
  - **DeepSeek Context Caching 最佳化**：鎖定 System Prompt 前綴位元組不變、原生 Tool Calls 不重複輸出工具說明、即時追蹤 `prompt_cache_hit_tokens` 與估算費用。
  - **Lazy Tool Groups（按需載入）**：預設僅啟用 `Core + Code`，處理文件或圖片時透過 `enable_toolset` 或頂部切換鈕動態掛載 `Document` / `Image`。
  - **Blob Store + 歷史輸出摺疊**：超過 `4 KB / 120 行` 的工具輸出自動卸載為 `@blob:<id>` 並保留頭尾預覽；過期工具輸出自動摺疊為單行墓碑，達 75% 預算時以不拆散 tool-call 配對的方式安全壓縮。
- 💻 **程式碼引擎 (`ferrite-tools-code`)**：`tree-sitter` 多語言（Rust / TS / TSX / JS / Python / MD / TOML）符號大綱（`code_outline`）、`.gitignore` 感知 `repo_map`、精準 Diff 與安全指令執行。
- 📄 **全文件引擎 (`ferrite-tools-doc`)**：支援 **Markdown、PDF、DOCX、XLSX、PPTX、CSV** 結構化檢視（`doc_inspect`）、局部讀取（`doc_read`）、新建（`doc_create`）、保留原樣式局部改寫（`doc_patch`）與本地零 Token `pdf_merge` / `pdf_split`（絕不把原始 OOXML 灌進 LLM）。
- 🎨 **純 Rust 本地修圖 + Ollama 視覺橋接 (`ferrite-tools-image`)**：
  - 單次工具呼叫串聯多步 Pipeline（`image_edit`：縮放、裁切、旋轉、翻轉、亮度／對比／模糊／銳化／灰階、補邊與 PNG/JPG/WebP 轉檔）、浮水印與拼圖（`image_composite`）、標註框／遮罩／馬賽克（`image_annotate`）、批次資料夾修圖（`image_batch`）、`resvg` SVG 轉高解析 PNG（`svg_to_png`）。
  - **Ollama 本地 VLM 視覺橋接（`image_understand`）**：以 **$0 API 費用**補足 DeepSeek 文字 API 無法看圖的缺口。
- 📊 **離線 `mermaid.js` 互動圖表**：嚴格 CSP 與 `securityLevel: 'strict'`、串流防閃爍、滾輪縮放與拖曳平移、深淺色主題同步、語法錯誤一鍵請 AI 修正、一鍵匯出 SVG 或透過 Rust `resvg` 轉 2x 高解析 PNG 至工作區。
- 🔒 **開源本機安全設計**：Windows Credential Manager（`keyring`）存 API Key、SQLite（`%APPDATA%\ferrite\ferrite.db`）存對話與遙測、AppData **Shadow Snapshots** 支援一鍵原子還原且絕不汙染工作區。

---

## 實測 Token 經濟效益（`ferrite bench`）

| 測試場景 | 傳統作法 Tokens | Ferrite v2 Tokens | 降幅 | 核心機制 |
|---|---:|---:|---:|---|
| Prompt + 工具 Schema | 6,348 | 1,625 | **-74.4%** | 移除重複工具說明 + Lazy Tool Groups |
| 程式碼導覽（240 行 Rust） | 2,268 | 330 | **-85.4%** | `tree-sitter` `code_outline` 取代整檔讀取 |
| Word 文件檢視（35 章節 DOCX） | 2,472 | 467 | **-81.1%** | 結構化 `doc_inspect` 取代原始 OOXML |
| 5 輪大型工具輸出對話 | 16,711 | 1,225 | **-92.7%** | BlobStore 卸載 + 過期工具輸出自動摺疊 |
| 圖表繪製（4 節點架構圖） | 347 | 22 | **-93.7%** | `mermaid.js` 語法 + Rust `resvg` 轉 PNG |
| **合計** | **28,146** | **3,669** | **-87.0%** | **搭配 DeepSeek Context Cache 折扣更顯著** |

---

## 下載安裝（Windows x64）

前往 [GitHub Releases](https://github.com/Mariuscheng/Ferrite/releases) 下載對應版本（無須另外安裝 Node.js 或 Rust，自動使用 Windows 10/11 內建 WebView2）：

- **安裝版**：`Ferrite_*_x64-setup.exe`（NSIS，使用者層安裝免管理員權限）或 `.msi`
- **綠色免安裝版**：`Ferrite_windows_x64_portable.zip`（含 `Ferrite.exe` 桌面版與 `ferrite-cli.exe`）
- **純命令列工具**：`ferrite-cli_windows_x64.zip`
- 隨附 `SHA256SUMS.txt` 供驗證檔案完整性（安全性與 SmartScreen 說明見 [SECURITY.md](SECURITY.md)）。

---

## 支援的 AI 供應商與雙模型設定

| 供應商 | 定位 | 原生 Tool Calls | 真實串流 | 備註 |
|---|---|---|---|---|
| **DeepSeek** | 主力推理與編排 | ✅ | ✅ (SSE + Reasoning) | 內建 `prompt_cache_hit_tokens` 命中率與費用追蹤 |
| **Ollama** | 本機零成本輔助 / 全離線 | ✅ | ✅ (NDJSON) | 支援本機 VLM 視覺橋接（如 `qwen2.5vl` / `gemma3`），API 費用 $0 |
| **OpenAI / Anthropic** | 可擴充供應商 | ✅ | ✅ | 可於桌面端設定視窗直接切換 |

### 推薦本機 Ollama 搭配（選配，開啟本地看圖與離線模式）

```powershell
# 1. 本地視覺模型（供 image_understand 替 DeepSeek 看圖，$0 API 費用）
ollama pull qwen2.5vl

# 2. 本地程式碼／全離線模型（無網路時可直接切換為主模型）
ollama pull qwen2.5-coder
```

---

## 可用工具清單（按 Lazy Tool Group 分組）

| 群組 | 載入方式 | 工具 | 說明 |
|---|---|---|---|
| **Core** | 預設啟用 | `read_file`、`write_file`、`replace_in_file`、`search_files`、`list_files`、`read_blob`、`enable_toolset` | 含硬上限截斷、Blob 補讀與按需啟用其他工具群組 |
| **Code** | 預設啟用 | `code_outline`、`repo_map`、`apply_diff`、`list_diff`、`get_file_diff`、`execute_command`、`compile`、`run_tests`、`create_project` | `tree-sitter` AST 符號大綱、`.gitignore` 專案地圖、安全指令執行 |
| **Document** | 按需啟用 | `doc_inspect`、`doc_read`、`doc_create`、`doc_patch`、`pdf_merge`、`pdf_split` | Markdown / DOCX / PPTX / XLSX / CSV / PDF 結構化讀寫與合併拆頁 |
| **Image** | 按需啟用 | `image_inspect`、`image_edit`、`image_composite`、`image_annotate`、`image_batch`、`svg_to_png`、`image_understand` | 純 Rust 本地修圖、馬賽克／標註、批次處理、SVG 轉 PNG、Ollama VLM |

---

## CLI 指令速查

```powershell
ferrite status            # 檢視目前供應商、模型與 %APPDATA%\ferrite 路徑
ferrite inspect .         # 輸出精簡工作區概覽與預估 Token 成本
ferrite snapshots .       # 列出目前工作區的 AppData Shadow Snapshots
ferrite bench             # 執行 5 場景 Token Economy 基準測試
ferrite rpc               # 啟動非同步 JSON-RPC 2.0 stdio 伺服器
```

---

## 專案結構

```text
ferrite/
├── .github/workflows/
│   ├── ci.yml                   # Windows CI（TS build / clippy / test / Token Benchmark）
│   └── release.yml              # 推 Tag (v*) 自動打包 NSIS / MSI / Portable / CLI 至 GitHub Releases
├── apps/
│   └── desktop/                 # Tauri v2 Windows 獨立桌面應用
│       ├── src/                 # TypeScript + Vite + 離線 mermaid.js + Token 儀表板 + Snapshot 時間軸
│       └── src-tauri/           # In-Process Rust 後端（直接連結 ferrite-core，無 Sidecar）
├── crates/
│   ├── ferrite-protocol/        # 共享多模態 ContentBlock、ToolGroup、RPC 與遙測型別
│   ├── ferrite-tools-code/      # tree-sitter 符號大綱與 .gitignore 感知 repo_map
│   ├── ferrite-tools-doc/       # Markdown / DOCX / PPTX / XLSX / CSV / PDF 結構化引擎
│   ├── ferrite-tools-image/     # 純 Rust 本地修圖、resvg SVG 轉 PNG、Ollama VLM 橋接
│   ├── ferrite-core/            # 核心引擎（Token Governor / SQLite / Blob / Snapshot / Keychain / Benchmark）
│   └── ferrite-cli/             # 獨立 CLI（status / inspect / snapshots / bench / async rpc）
├── docs/ARCHITECTURE.md         # Ferrite v2 系統架構設計文件
├── CONTRIBUTING.md              # Windows 開發與發布指南
└── SECURITY.md                  # 隱私、Windows 憑證管理與安全政策
```

---

## 從原始碼建置（Windows x64）

```powershell
# 1. 安裝並建置桌面端前端（離線打包 mermaid.js 至 apps/desktop/dist）
npm --prefix apps\desktop install
npm --prefix apps\desktop run build

# 2. 執行全 Workspace 靜態檢查、測試與 Token 基準測試
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p ferrite-cli -- bench

# 3. 啟動 Tauri v2 桌面端開發模式
npm --prefix apps\desktop run tauri dev
```

更多開發與發版細節請參閱 [CONTRIBUTING.md](CONTRIBUTING.md)。

---

## 本機資料與隱私

所有執行期資料皆集中於 `%APPDATA%\ferrite\`（不汙染使用者工作區）：

```text
%APPDATA%\ferrite\
├── config.toml      # 非敏感設定（API Key 改存於 Windows 憑證管理員）
├── ferrite.db       # SQLite 對話與 Token Telemetry 資料庫
├── blobs\           # 大型工具輸出 Content-Addressable 暫存
└── snapshots\       # 修改前 Shadow Snapshots（支援一鍵原子還原）
```

---

## 授權

MIT License — 詳見 [LICENSE.md](LICENSE.md)。
