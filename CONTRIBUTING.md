# Contributing to Ferrite v2

感謝你對 **Ferrite v2** 的興趣！這是一份針對 Windows 開發者整理的本機建置、測試與貢獻指南。

## 前置環境（Windows x64）

1. **Rust 1.85+**（`x86_64-pc-windows-msvc`）與 Visual Studio Build Tools（含「使用 C++ 的桌面開發」）
2. **Node.js 20+**（用於建置 `apps/desktop` 的 TypeScript / Vite / `mermaid.js` 前端）
3. **Windows 10/11 內建 WebView2 Runtime**（Tauri v2 自動複用系統 WebView2）

> 💡 **Windows 開發加速與防誤報建議**：建議將專案的 `target\` 目錄加入 Windows Defender 排除清單，可顯著加快 Rust 增量編譯，並避免本機未簽章 Debug 執行檔觸發啟發式誤報。

## 常用開發指令

```powershell
# 1. 安裝並建置桌面端前端（離線打包 mermaid.js 至 apps/desktop/dist）
npm --prefix apps\desktop install
npm --prefix apps\desktop run build

# 2. 執行全 Workspace Clippy（零警告門檻）與單元／整合測試
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 3. 執行 Token Economy 基準測試
cargo run -p ferrite-cli -- bench

# 4. 啟動 Tauri v2 桌面開發模式
npm --prefix apps\desktop run tauri dev
```

## 發布新版本（GitHub Releases）

1. 同步更新 [Cargo.toml](Cargo.toml)、[apps/desktop/package.json](apps/desktop/package.json) 與 [apps/desktop/src-tauri/tauri.conf.json](apps/desktop/src-tauri/tauri.conf.json) 的版本號。
2. 確認 CI 綠燈後建立並推送 Tag：
   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```
3. [.github/workflows/release.yml](.github/workflows/release.yml) 會自動建置 Windows NSIS `.exe`、`.msi`、Portable `.zip`、`ferrite-cli_windows_x64.zip` 與 `SHA256SUMS.txt` 並上傳為 GitHub Release Draft。

## 程式碼規範

- 嚴守 **Token Economy 原則**：所有新增工具都必須設有明確輸出上限、遵守漸進式揭露（先 `inspect` 再 `read`），不得將未受控的大檔案或原始 OOXML 灌入 LLM Context。
- 所有修改工作區的工具都必須經過 `ToolRegistry::resolve_workspace_path` 沙盒驗證，並在寫入前觸發 `ShadowSnapshotStore`。
- 送出 PR 前請確保 `cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 與 `npm --prefix apps/desktop run build` 皆通過。
