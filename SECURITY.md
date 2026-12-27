# Security Policy — Ferrite v2

## 100% 本機優先與隱私保證

- **零遙測、零雲端同步**：Ferrite 不會將你的專案程式碼、文件、圖片或對話紀錄上傳至任何第三方遙測伺服器。所有 API 呼叫僅直接送往你自行設定的供應商（如 DeepSeek 或本機 `http://localhost:11434` Ollama）。
- **API Key 系統級保護**：API Key 透過 Rust `keyring` 儲存於 **Windows Credential Manager（憑證管理員）**，不會以明文落盤於專案工作區，也不會寫入 Git。
- **工作區路徑沙盒**：所有檔案、文件與圖片工具皆強制經過 `ToolRegistry::resolve_workspace_path` 規範化檢查，禁止透過 `..` 或絕對路徑存取工作區以外的系統檔案。
- **AppData Shadow Snapshots**：所有修改動作執行前會自動將原檔（支援程式碼與二進位文件／圖片）備份至 `%APPDATA%\ferrite\snapshots\`，不汙染使用者工作區，並可隨時一鍵原子還原。
- **危險指令攔截**：內建指令安全過濾器，攔截 `rm -rf`、`del /f`、`rd /s`、`format`、`git clean -f` 等不可逆破壞性命令。
- **離線嚴格 CSP 與 XSS 防護**：桌面端前端離線打包 `mermaid.js`，強制 `securityLevel: 'strict'`、Markdown 輸出經 `DOMPurify` 清洗，且 CSP 禁止載入外部腳本。

## 關於 Windows SmartScreen 與防毒啟發式誤報說明

Ferrite 為個人開源專案，GitHub Releases 內未經付費商業 EV 憑證簽章的 Windows `.exe`／`.msi` 執行檔，偶爾可能因同時包含 Windows 憑證管理員呼叫（`keyring`）、子行程執行（`execute_command`）與 HTTPS 請求而被防毒軟體的機器學習規則（`!ml`）誤報。

- 所有 Release 均由 GitHub Actions 從公開原始碼直接建置，並附帶 **`SHA256SUMS.txt`** 供核對。
- 你也可以隨時依照 [CONTRIBUTING.md](CONTRIBUTING.md) 於本機從原始碼自行編譯。

## 回報安全漏洞

若發現任何路徑逃逸、命令注入、XSS 或憑證洩漏問題，請透過 GitHub Security Advisories 私下回報，避免在公開 Issue 中揭露可利用細節。
