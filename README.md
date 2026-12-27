# 🧲 Ferrite v2

> **本機優先（Local-First）、開源、極致低 Token 消耗的個人通用型 AI Harness（Windows x64）**

Ferrite v2 是一個獨立安裝於本機的 **Tauri v2（Rust In-Process 核心 + TypeScript UI + 離線 `mermaid.js`）** 桌面應用與 CLI 工具，專為「**建立與改寫程式碼、PDF / Office 文件、本地修圖與圖表**」打造，並透過 **DeepSeek Context Caching + Ollama 本機零成本輔助**大幅降低 Token 消耗。

---

## 核心特色

- 🧠 **Token Economy 治理引擎（Token Governor）**：
  - **DeepSeek Context Caching 最佳化**：鎖定 System Prompt 前綴位元組不變、原生 Tool Calls 不重複輸出工具說明、即時追蹤 `prompt_cache_hit_tokens` 與估算費用。
  - **Lazy Tool Groups（按需載入）**：預設僅啟用 `Core + Code`，處理文件或圖片時再透過 `enable_toolset` 動態掛載 `Document` / `Image`。
  - **Blob Store + 歷史輸出摺疊**：超過 `4 KB / 120 行` 的工具輸出自動卸載為 `@blob:<id>` 並保留頭尾預覽；過期工具輸出自動摺疊為單行墓碑，超預算時以不拆散 tool-call 配對的方式安全壓縮。
- 💻 **程式碼引擎 (`ferrite-tools-code`)**：`tree-sitter` 多語言（Rust / TS / TSX / JS / Python / MD / TOML）符號大綱（`code_outline`）、`.gitignore` 感知 `repo_map`、精準 Diff 與安全指令執行。
- 📄 **全文件引擎 (`ferrite-tools-doc`)**：支援 **Markdown、PDF、DOCX、XLSX、PPTX、CSV** 結構化檢視（`doc_inspect`）、局部讀取（`doc_read`）、新建（`doc_create`）、保留原樣式局部改寫（`doc_patch`）與本地零 Token `pdf_merge` / `pdf_split`（絕不把原始 OOXML 灌進 LLM）。
- 🎨 **純 Rust 本地修圖 + Ollama 視覺橋接 (`ferrite-tools-image`)**：
  - 單次工具呼叫串聯多步 Pipeline（`image_edit`：縮放、裁切、旋轉、翻轉、亮度／對比／模糊／銳化／灰階、補邊與 PNG/JPG/WebP 轉檔）、浮水印與拼圖（`image_composite`）、標註框／遮罩／馬賽克（`image_annotate`）、批次資料夾修圖（`image_batch`）、`resvg` SVG 轉高解析 PNG（`svg_to_png`）。
  - **Ollama 本地 VLM 視覺橋接（`image_understand`）**：以 **\$0 API 費用**補足 DeepSeek 文字 API 無法看圖的缺口。
- 📊 **離線 `mermaid.js` 互動圖表**：嚴格 CSP 與 `securityLevel: 'strict'`、串流防閃爍、縮放拖曳、深淺色主題同步、一鍵匯出 SVG 或透過 Rust `resvg` 轉 2x 高解析 PNG 至工作區。
- 🔒 **開源本機安全設計**：Windows Credential Manager（`keyring`）存 API Key、SQLite（`%APPDATA%\ferrite\ferrite.db`）存對話與遙測、AppData **Shadow Snapshots** 支援一鍵原子還原且絕不汙染專案目錄。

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

請前往本倉庫的 **GitHub Releases** 下載對應版本：
- **Windows 安裝版**：`Ferrite_*_x64-setup.exe`（NSIS，使用者層安裝免管理員權限）或 `.msi`
- **Windows 綠色免安裝版**：`Ferrite_windows_x64_portable.zip`（內含桌面版與 `ferrite-cli.exe`）
- **純命令列工具**：`ferrite-cli_windows_x64.zip`
- 隨附 `SHA256SUMS.txt` 供驗證檔案完整性。

---

## 專案架構

詳細設計請見 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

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
└── SECURITY.md                  # 隱私與安全政策
```

---

## 本機開發與驗證

```powershell
# 建置前端（TypeScript 檢查 + Vite 離線打包 mermaid.js）
npm --prefix apps\desktop install
npm --prefix apps\desktop run build

# 執行全部 Rust Workspace 檢查與測試
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 執行 Token Economy 5 場景量化基準測試
cargo run -p ferrite-cli -- bench

# 啟動 Tauri v2 桌面端開發模式
npm --prefix apps\desktop run tauri dev
```

---

## 重構里程碑（v2.0 完成）

- [x] **Architecture v2.2 定案**
- [x] **Phase 0**：Cargo Workspace 解耦、移除 VS Code 遺留、Token Telemetry 與輸出上限防爆倉
- [x] **Phase 1**：多模態 `ContentBlock`、SQLite、Blob Store、Shadow Snapshots、Keychain、Token Governor、DeepSeek/Ollama 真實串流與 `CancellationToken`
- [x] **Phase 2**：`ferrite-tools-code`、`ferrite-tools-doc`、`ferrite-tools-image`、Ollama 本地視覺橋接與 Lazy Tool Groups
- [x] **Phase 3**：Tauri v2 獨立 Windows 桌面應用、離線 `mermaid.js`、Token 儀表板與一鍵還原時間軸
- [x] **Phase 4**：Windows CI/CD 與 GitHub Releases 自動打包、Token Economy Benchmark Suite 與開源文件

---

## 授權

MIT License — 詳見 [LICENSE.md](LICENSE.md)。
