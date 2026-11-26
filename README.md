# Gamenet Manager Pro — Tauri Build

همان UI دقیق پروژهٔ الکترون (بدون تغییر حتی یک خط کد UI)، با هستهٔ **Rust** به‌جای Chromium+Node.

| | Electron | این build (Tauri) |
|---|---|---|
| Installer | 81 MB | ~5–10 MB |
| نصب‌شده | ~300 MB | ~20 MB |
| رم آسایش | 150–250 MB | 60–120 MB |
| شروع | ۲–۴ ثانیه | ~۱ ثانیه |

## معماری

- `ui/` — کپی کامل `index.html` + `src/` + `assets/` از پروژهٔ اصلی. فقط دو تفاوت:
  - `src/js/tauri-bridge.js` (جدید): همان API `window.gamenet.*` که `preload.js` می‌ساخت، این‌بار روی `__TAURI__.core.invoke` — به همین دلیل **app.js و بقیهٔ UI دست‌نخورده‌اند**.
  - تگ CSP حذف شد (Tauri آن را از `tauri.conf.json` تزریق می‌کند؛ همان سیاست سخت‌گیرانه + `ipc: http://ipc.localhost`).
- `src-tauri/src/commands.rs` — کل سطح IPC با همان منطق و همان کاربردهای امنیتی:
  `backup_write/read` (با همان سیاست نگهداری ۴۸/۳۰/۳۰)، `get_paths`،
  `device_fingerprint` (MachineGuid — **بایت‌به‌بایت هم‌ارز الکترون**، لایسنس‌های موجود کار می‌کنند)،
  `device_fingerprint_legacy` (MAC)، `license_clock` (دو mirror + تشخیص rollback)،
  `open_external` (فقط https/http/mailto)، `sms_send` (بدون redirect، DNS-pinned، سقف 64KB،
  رد SSRF)، `agent_request` (فقط LAN IPv4، پورت 48721)، `pos_request`،
  `secret_encrypt/decrypt` (DPAPI ویندوز، همان فرمت `enc:v1:`) — همهٔ خروجی‌ها
  `localStorage` رندر را کامل نگه می‌دارند.

## ساخت

```powershell
# 1. Rust (اگر نصب نیست) — یک بار
winget install Rustlang.Rustup
rustup default stable

# 2. وابستگی‌ها و اجرا
cd tauri-port
npm install
npm run dev        # اجرای آزمایشی

# 3. ساخت installer
npm run build      # خروجی: src-tauri/target/release/bundle/nsis/*.exe
```

### نکته‌ها
- `config.local.json` (اگر دارید) را داخل `ui/` کپی کنید.
- WebView2 روی ویندوز ۱۰/۱۱ از قبل نصب است؛ روی خیلی قدیمی‌ها نصب‌کنندهٔ NSIS خودش نصبش می‌کند.
- `git init` جدید برای این پوشه: `cd tauri-port && git init -b main` و push به ریپوی جدید.
