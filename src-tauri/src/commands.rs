#![allow(clippy::too_many_arguments)]

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use tauri::Manager;

/* =====================================================================
 * Helpers: paths, ip math, hashing
 * ===================================================================== */

fn data_dir(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}

fn ipv4_to_int(ip: Ipv4Addr) -> u32 {
    u32::from(ip)
}

fn in_v4(ip: Ipv4Addr, base: &str, bits: u8) -> bool {
    let base: Ipv4Addr = match base.parse() {
        Ok(b) => b,
        Err(_) => return false,
    };
    if bits == 0 {
        return true;
    }
    let mask = if bits >= 32 { u32::MAX } else { u32::MAX << (32 - bits) };
    (ipv4_to_int(ip) & mask) == (ipv4_to_int(base) & mask)
}

/// Same range list as main.js isPrivateAddress(): private, loopback, link-local,
/// CGNAT, multicast, documentation and the unassigned ranges are all rejected,
/// so the SMS client can never become an SSRF primitive.
fn is_private_v4(ip: Ipv4Addr) -> bool {
    [
        ("0.0.0.0", 8),
        ("10.0.0.0", 8),
        ("100.64.0.0", 10),
        ("127.0.0.0", 8),
        ("169.254.0.0", 16),
        ("172.16.0.0", 12),
        ("192.0.0.0", 24),
        ("192.0.2.0", 24),
        ("192.168.0.0", 16),
        ("198.18.0.0", 15),
        ("198.51.100.0", 24),
        ("203.0.113.0", 24),
        ("224.0.0.0", 4),
        ("240.0.0.0", 4),
    ]
    .iter()
    .any(|(b, bits)| in_v4(ip, b, *bits))
}

/// IPv6: fail closed for everything outside global unicast 2000::/3, exactly
/// like main.js — this covers loopback, ULA, link-local, IPv4-mapped forms,
/// Teredo and 6to4. A simple prefix list misses the expanded forms.
fn is_private_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.octets();
    let first = (u16::from(seg[0]) << 8) | u16::from(seg[1]);
    if (first & 0xe000) != 0x2000 {
        return true;
    }
    let s = ip.to_string();
    let low = s.to_lowercase();
    if low.starts_with("2001:db8:") || low.starts_with("2001:0db8:") {
        return true;
    }
    if low.starts_with("2001:0:") || low.starts_with("2001:00:") {
        return true;
    }
    if low.starts_with("2002:") {
        return true;
    }
    false
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_lan_v4(ip: Ipv4Addr) -> bool {
    [
        ("10.0.0.0", 8),
        ("172.16.0.0", 12),
        ("192.168.0.0", 16),
        ("169.254.0.0", 16),
    ]
    .iter()
    .any(|(b, bits)| in_v4(ip, b, *bits))
}

/// main.js hostIsBlocked()
fn host_is_blocked(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_lowercase();
    if h.is_empty() {
        return true;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    if h == "metadata.google.internal" || h.ends_with(".internal") || h.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return is_private(ip);
    }
    false
}

/// main.js resolvePublicIp(): resolve once, validate every answer is public,
/// and hand the single pinned address to the HTTP client (DNS rebinding
/// protection). Returns the pinned SocketAddr for reqwest's `.resolve()`.
fn resolve_public_ip(host: &str, port: u16) -> Result<SocketAddr, String> {
    if host_is_blocked(host) {
        return Err("destination is not allowed".into());
    }
    let direct: Result<IpAddr, _> = host.parse();
    if let Ok(ip) = direct {
        if is_private(ip) {
            return Err("destination resolves to a private address".into());
        }
        return Ok(SocketAddr::new(ip, port));
    }
    let list: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| "destination did not resolve".to_string())?
        .collect();
    if list.is_empty() {
        return Err("destination did not resolve".into());
    }
    for a in &list {
        if is_private(a.ip()) {
            return Err("destination resolves to a private address".into());
        }
    }
    Ok(list[0])
}

fn bad_ip(ip: &str) -> Option<&'static str> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return Some("bad ip");
    }
    for p in parts {
        match p.parse::<u16>() {
            Ok(n) if n <= 255 => {}
            _ => return Some("bad ip"),
        }
    }
    None
}

/* =====================================================================
 * Commands: backup
 * ===================================================================== */

fn backup_dir(app: &tauri::AppHandle) -> PathBuf {
    data_dir(app).join("backups")
}

fn backup_file_path(dir: &PathBuf, name: Option<&str>) -> PathBuf {
    let raw = name.unwrap_or("gamenet-backup").to_string();
    let mut safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    safe.truncate(80);
    if !safe.ends_with(".json") {
        safe.push_str(".json");
    }
    dir.join(safe)
}

fn prune_backups(dir: &PathBuf) {
    // Keep (same policy as main.js):
    //   - the newest 48 hourly auto mirrors (~2 days, fine-grained)
    //   - the newest auto mirror of each of the last 30 days
    //   - the newest 30 manual/daily backups
    // Unknown files are never deleted.
    let mut files: Vec<(String, u64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") {
                let t = e
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                files.push((name, t));
            }
        }
    }
    files.sort_by(|a, b| b.1.cmp(&a.1));

    let autos: Vec<&(String, u64)> = files.iter().filter(|(f, _)| f.starts_with("gamenet-auto-")).collect();
    let manuals: Vec<&(String, u64)> = files.iter().filter(|(f, _)| f.starts_with("gamenet-backup-")).collect();

    let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (f, _) in autos.iter().take(48) {
        keep.insert((*f).clone());
    }
    let mut days: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (f, _) in &autos {
        // gamenet-auto-YYYY-MM-DDTHH...
        if let Some(d) = f.get(13..23) {
            if days.contains(d) {
                continue;
            }
            days.insert(d.to_string());
            keep.insert((*f).clone());
            if days.len() >= 30 {
                break;
            }
        }
    }
    for (f, _) in manuals.iter().take(30) {
        keep.insert((*f).clone());
    }

    for (f, _) in &files {
        if keep.contains(f) {
            continue;
        }
        if !(f.starts_with("gamenet-auto-") || f.starts_with("gamenet-backup-")) {
            continue; // never touch unknown/user files
        }
        let _ = std::fs::remove_file(dir.join(f));
    }
}

#[tauri::command]
pub async fn backup_write(
    app: tauri::AppHandle,
    name: Option<String>,
    data: String,
) -> Result<Value, Value> {
    if data.is_empty() {
        return Ok(json!({ "ok": false, "error": "empty backup" }));
    }
    if data.len() > 50 * 1024 * 1024 {
        return Ok(json!({ "ok": false, "error": "backup too large (>50MB)" }));
    }
    if serde_json::from_str::<Value>(&data).is_err() {
        return Ok(json!({ "ok": false, "error": "invalid JSON" }));
    }
    let dir = backup_dir(&app);
    std::fs::create_dir_all(&dir).map_err(|e| json!({ "ok": false, "error": e.to_string() }))?;
    let target = backup_file_path(&dir, name.as_deref());
    let tmp = target.with_extension("json.tmp");
    std::fs::write(&tmp, data.as_bytes()).map_err(|e| json!({ "ok": false, "error": e.to_string() }))?;
    std::fs::rename(&tmp, &target).map_err(|e| json!({ "ok": false, "error": e.to_string() }))?;
    prune_backups(&dir);
    Ok(json!({ "ok": true, "path": target.to_string_lossy() }))
}

#[tauri::command]
pub async fn backup_read(app: tauri::AppHandle, name: Option<String>) -> Result<Value, Value> {
    let dir = backup_dir(&app);
    match name {
        Some(n) if !n.is_empty() => {
            let p = backup_file_path(&dir, Some(&n));
            match std::fs::read_to_string(&p) {
                Ok(data) => Ok(json!({ "ok": true, "data": data })),
                Err(e) => Ok(json!({ "ok": false, "error": e.to_string() })),
            }
        }
        _ => {
            let mut files: Vec<(String, u64)> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.ends_with(".json") {
                        let t = e
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        files.push((name, t));
                    }
                }
            }
            files.sort_by(|a, b| b.1.cmp(&a.1));
            match files.first() {
                Some((f, _)) => match std::fs::read_to_string(dir.join(f)) {
                    Ok(data) => Ok(json!({ "ok": true, "data": data, "name": f })),
                    Err(e) => Ok(json!({ "ok": false, "error": e.to_string() })),
                },
                None => Ok(json!({ "ok": false, "error": "no backup found" })),
            }
        }
    }
}

#[tauri::command]
pub async fn get_paths(app: tauri::AppHandle) -> Result<Value, Value> {
    let version = app.package_info().version.to_string();
    Ok(json!({
        "ok": true,
        "userData": data_dir(&app).to_string_lossy(),
        "backups": backup_dir(&app).to_string_lossy(),
        "version": version,
    }))
}

/* =====================================================================
 * Commands: device fingerprint (license binding)
 * ===================================================================== */

/// Node's os.arch() names — licenses issued by the Electron build were hashed
/// with these, so the Tauri build must produce byte-identical fingerprints.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "arm" => "arm",
        _ => std::env::consts::ARCH,
    }
}

fn windows_machine_guid() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        (|| -> Result<String, Box<dyn std::error::Error>> {
            let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
            let key = hk.open_subkey(r"SOFTWARE\Microsoft\Cryptography")?;
            let guid: String = key.get_value("MachineGuid")?;
            Ok(guid.to_lowercase())
        })()
        .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

const TRANSIENT_MAC_PREFIXES: [&str; 10] = [
    "00:05:69", "00:0c:29", "00:1c:42", "00:15:5d", "00:50:56", "02:42:ac", "0a:00:27", "00:16:3e",
    "00:1b:78", "08:00:27",
];

fn is_transient_mac(mac: &str) -> bool {
    if mac.starts_with("00:00:00") {
        return true;
    }
    TRANSIENT_MAC_PREFIXES.iter().any(|p| mac.starts_with(p))
}

fn permanent_macs() -> Vec<String> {
    use sysinfo::Networks;
    let mut out: Vec<String> = Vec::new();
    let nets = Networks::new_with_refreshed_list();
    for (_name, data) in &nets {
        let mac = data.mac_address().to_string().to_lowercase();
        if mac.is_empty() || mac == "00:00:00:00:00:00" || is_transient_mac(&mac) {
            continue;
        }
        if !out.contains(&mac) {
            out.push(mac);
        }
    }
    out.sort();
    out
}

#[tauri::command]
pub async fn device_fingerprint() -> Result<Value, Value> {
    let guid = windows_machine_guid();
    let fp = if !guid.is_empty() {
        let raw = format!("guid|{}|win32|{}", guid, node_arch());
        Some(sha256_hex(&raw))
    } else {
        // fallback identical in shape to main.js legacyDeviceFingerprint()
        let macs = permanent_macs();
        let platform = "win32";
        let arch = node_arch();
        let user = std::env::var("USERNAME").unwrap_or_default();
        let raw = if !macs.is_empty() {
            format!("{}|{}|{}", macs[0], platform, arch)
        } else {
            let cpu = cpu_model();
            format!("{}|{}|{}|{}|{}|{}", platform, arch, user, cpu, platform, arch)
        };
        Some(sha256_hex(&raw))
    };
    match fp {
        Some(fp) => Ok(json!({ "ok": true, "fp": fp })),
        None => Ok(json!({ "ok": false, "error": "unavailable" })),
    }
}

fn cpu_model() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        (|| -> Result<String, Box<dyn std::error::Error>> {
            let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
            let key = hk.open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")?;
            let v: String = key.get_value("ProcessorNameString")?;
            Ok(v)
        })()
        .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[tauri::command]
pub async fn device_fingerprint_legacy() -> Result<Value, Value> {
    let macs = permanent_macs();
    let user = std::env::var("USERNAME").unwrap_or_default();
    let cpu = cpu_model();
    let platform = "win32";
    let arch = node_arch();
    let stable = if !macs.is_empty() {
        macs[0].clone()
    } else {
        format!("{}|{}|{}|{}", platform, arch, user, cpu)
    };
    let raw = format!("{}|{}|{}", stable, platform, arch);
    Ok(json!({ "ok": true, "fp": sha256_hex(&raw) }))
}

/* =====================================================================
 * Command: license clock (anti-rollback, two mirrors, atomic writes)
 * ===================================================================== */

#[tauri::command]
pub async fn license_clock(app: tauri::AppHandle, now_value: f64) -> Result<Value, Value> {
    if !now_value.is_finite() || now_value <= 0.0 {
        return Ok(json!({ "ok": false, "error": "bad time" }));
    }
    let now = now_value as u64;
    let dir = data_dir(&app);
    let files = ["license-clock.json", "license-clock-mirror.json"];
    let mut last: u64 = 0;
    for fname in files {
        if let Ok(text) = std::fs::read_to_string(dir.join(fname)) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let n = v.get("last").and_then(|x| x.as_u64()).unwrap_or(0);
                last = last.max(n);
            }
        }
    }
    let tolerance: u64 = 6 * 60 * 60 * 1000;
    if last > 0 && now < last.saturating_sub(tolerance) {
        return Ok(json!({ "ok": true, "tampered": true, "last": last }));
    }
    if now > last {
        for fname in files {
            let f = dir.join(fname);
            let tmp = dir.join(format!("{}.tmp", fname));
            if std::fs::write(&tmp, json!({ "last": now }).to_string().as_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, &f);
            }
        }
    }
    Ok(json!({ "ok": true, "tampered": false, "last": last.max(now) }))
}

/* =====================================================================
 * Command: open_external (https/http/mailto only)
 * ===================================================================== */

#[tauri::command]
pub async fn open_external(app: tauri::AppHandle, url: String) -> Result<Value, Value> {
    let u = match url::Url::parse(&url) {
        Ok(u) => u,
        Err(e) => return Ok(json!({ "ok": false, "error": e.to_string() })),
    };
    if !matches!(u.scheme(), "https" | "http" | "mailto") {
        return Ok(json!({ "ok": false, "error": "blocked protocol" }));
    }
    use tauri_plugin_opener::OpenerExt;
    match app.opener().open_url(u.as_str(), None::<&str>) {
        Ok(_) => Ok(json!({ "ok": true })),
        Err(e) => Ok(json!({ "ok": false, "error": e.to_string() })),
    }
}

/* =====================================================================
 * Shared HTTP plumbing (bounded response, no redirects, pinned DNS)
 * ===================================================================== */

const MAX_RESPONSE: usize = 65536;

async fn read_bounded(
    resp: reqwest::Response,
) -> Result<(u16, Vec<u8>), String> {
    let status = resp.status().as_u16();
    use futures_util::StreamExt;
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if buf.len() + chunk.len() > MAX_RESPONSE {
            return Err("response too large (>64KB)".into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((status, buf))
}

fn http_error(e: &str) -> Value {
    json!({ "ok": false, "error": e })
}

/* =====================================================================
 * Command: sms_send (firewall-checked, DNS-pinned HTTP client for SMS gateways)
 * ===================================================================== */

#[tauri::command]
pub async fn sms_send(opts: Value) -> Result<Value, Value> {
    let raw_url = opts
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if raw_url.len() > 4096 {
        return Ok(http_error("URL too long"));
    }
    let u = match url::Url::parse(&raw_url) {
        Ok(u) => u,
        Err(e) => return Ok(http_error(&e.to_string())),
    };
    if !matches!(u.scheme(), "https" | "http") {
        return Ok(http_error("blocked protocol"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Ok(http_error("credentials in URL are not allowed"));
    }
    let host = match u.host_str() {
        Some(h) => h.to_string(),
        None => return Ok(http_error("destination is not allowed")),
    };
    let port = u.port_or_known_default().unwrap_or(if u.scheme() == "https" { 443 } else { 80 });
    let pinned = match resolve_public_ip(&host, port) {
        Ok(p) => p,
        Err(e) => return Ok(http_error(&e)),
    };

    let method = opts
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("GET")
        .to_uppercase();
    if method != "GET" && method != "POST" {
        return Ok(http_error("blocked method"));
    }

    let mut header_count = 0usize;
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(h) = opts.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in h {
            header_count += 1;
            if header_count > 30 {
                return Ok(http_error("too many headers"));
            }
            if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Ok(http_error("invalid header name"));
            }
            let hv = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => String::new(),
                _ => return Ok(http_error("invalid header value")),
            };
            if hv.len() > 4096 || hv.contains('\r') || hv.contains('\n') {
                return Ok(http_error("invalid header value"));
            }
            headers.push((k.clone(), hv));
        }
    }

    let body: Option<String> = opts.get("body").and_then(|v| v.as_str()).map(|s| s.to_string());
    if let Some(b) = &body {
        if b.len() > 65536 {
            return Ok(http_error("body too large"));
        }
    }

    let path = match u.query() {
        Some(q) => format!("{}?{}", u.path(), q),
        None => u.path().to_string(),
    };
    /* rebuild the authority so an explicit :port in the gateway URL is kept
     * (the pinned address uses the same port) */
    let authority = match u.port() {
        Some(p) => format!("{}:{}", host, p),
        None => host.clone(),
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .connect_timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .resolve(&host, pinned)
        .build();
    let client = match client {
        Ok(c) => c,
        Err(e) => return Ok(http_error(&e.to_string())),
    };

    let mut req = match method.as_str() {
        "POST" => client.post(format!("{}://{}{}", u.scheme(), authority, path)),
        _ => client.get(format!("{}://{}{}", u.scheme(), authority, path)),
    };
    for (k, v) in &headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(b) = &body {
        if method != "GET" {
            req = req.body(b.clone());
        }
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return Ok(http_error(&e.to_string())),
    };
    match read_bounded(resp).await {
        Ok((status, buf)) => {
            let text = String::from_utf8_lossy(&buf);
            Ok(json!({
                "ok": status >= 200 && status < 300,
                "status": status,
                "body": text.chars().take(500).collect::<String>(),
            }))
        }
        Err(e) => Ok(json!({ "ok": false, "status": 0, "error": e })),
    }
}

/* =====================================================================
 * Command: agent_request (LAN agent: warn / lock / unlock / shutdown / status)
 * ===================================================================== */

const AGENT_PORT: u16 = 48721;

#[tauri::command]
pub async fn agent_request(ip: String, path: String, token: String) -> Result<Value, Value> {
    let ip = ip.trim().to_string();
    if !token.is_empty()
        && (token.len() < 16
            || token.len() > 128
            || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    {
        return Ok(json!({ "ok": false, "error": "bad token" }));
    }
    if bad_ip(&ip).is_some() {
        return Ok(json!({ "ok": false, "error": "bad ip" }));
    }
    let v4: Ipv4Addr = match ip.parse() {
        Ok(v) => v,
        Err(_) => return Ok(json!({ "ok": false, "error": "bad ip" })),
    };
    if !is_lan_v4(v4) {
        return Ok(json!({ "ok": false, "error": "ip must be on the local network" }));
    }
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.len() > 2048
        || !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~/?&=%+:@".contains(c))
    {
        return Ok(json!({ "ok": false, "error": "bad path" }));
    }

    let url = format!("http://{}:{}{}", ip, AGENT_PORT, path);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| json!({ "ok": false, "error": e.to_string() }))?;

    let mut req = client.get(&url);
    if !token.is_empty() {
        req = req.header("X-Agent-Token", &token);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return Ok(http_error(&e.to_string())),
    };
    match read_bounded(resp).await {
        Ok((status, buf)) => {
            let text = String::from_utf8_lossy(&buf);
            let parsed: Result<Value, _> = serde_json::from_str(&text);
            let has = parsed.is_ok() && !text.trim().is_empty();
            Ok(json!({
                "ok": status >= 200 && status < 300 && has,
                "status": status,
                "data": parsed.ok(),
                "error": if has { Value::Null } else { json!("agent returned no JSON") },
            }))
        }
        Err(e) => Ok(json!({ "ok": false, "error": e })),
    }
}

/* =====================================================================
 * Command: pos_request (LAN POS terminal: bare IPv4 + safe path + JSON body)
 * ===================================================================== */

#[tauri::command]
pub async fn pos_request(opts: Value) -> Result<Value, Value> {
    let ip = opts
        .get("ip")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let port = opts.get("port").and_then(|v| v.as_u64()).unwrap_or(80);
    let raw_path = opts
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("/charge")
        .trim()
        .to_string();
    let path = if raw_path.is_empty() { "/charge".to_string() } else { raw_path };
    let amount = opts.get("amount").and_then(|v| v.as_f64()).unwrap_or(0.0);

    if bad_ip(&ip).is_some() {
        return Ok(json!({ "ok": false, "error": "bad ip" }));
    }
    let v4: Ipv4Addr = match ip.parse() {
        Ok(v) => v,
        Err(_) => return Ok(json!({ "ok": false, "error": "bad ip" })),
    };
    if !is_lan_v4(v4) {
        return Ok(json!({ "ok": false, "error": "ip must be on the local network" }));
    }
    if !(1..=65535).contains(&port) {
        return Ok(json!({ "ok": false, "error": "bad port" }));
    }
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.len() > 2048
        || !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~/?&=%+:@".contains(c))
    {
        return Ok(json!({ "ok": false, "error": "bad path" }));
    }
    if !amount.is_finite() || amount < 0.0 || amount > 1e12 {
        return Ok(json!({ "ok": false, "error": "bad amount" }));
    }

    let body = json!({
        "amount": (amount.round() as i64),
        "source": "gamenet-manager",
    })
    .to_string();

    let url = format!("http://{}:{}{}", ip, port, path);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| json!({ "ok": false, "error": e.to_string() }))?;

    let resp = match client
        .post(&url)
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Ok(http_error(&e.to_string())),
    };
    match read_bounded(resp).await {
        Ok((status, buf)) => {
            let text = String::from_utf8_lossy(&buf);
            let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let has_json = !parsed.is_null();
            Ok(json!({
                "ok": status >= 200 && status < 300,
                "status": status,
                "data": if has_json { parsed } else { Value::Null },
                "body": text.chars().take(500).collect::<String>(),
            }))
        }
        Err(e) => Ok(json!({ "ok": false, "status": 0, "error": e })),
    }
}

/* =====================================================================
 * Commands: secret_encrypt / secret_decrypt (Windows DPAPI, same as safeStorage)
 * ===================================================================== */

#[cfg(windows)]
mod dpapi {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: plain.len() as u32,
                pbData: plain.as_ptr() as *mut u8,
            };
            let mut out = CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            };
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| format!("DPAPI encrypt failed: {e}"))?;
            let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(HLOCAL(out.pbData.cast()));
            Ok(data)
        }
    }

    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: blob.len() as u32,
                pbData: blob.as_ptr() as *mut u8,
            };
            let mut out = CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            };
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| format!("DPAPI decrypt failed: {e}"))?;
            let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(HLOCAL(out.pbData.cast()));
            Ok(data)
        }
    }
}

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

#[tauri::command]
pub async fn secret_encrypt(plain: String) -> Result<Value, Value> {
    if plain.len() > 8192 {
        return Ok(json!({ "ok": false, "error": "secret too long" }));
    }
    #[cfg(windows)]
    {
        match dpapi::protect(plain.as_bytes()) {
            Ok(blob) => Ok(json!({ "ok": true, "data": format!("enc:v1:{}", B64.encode(&blob)) })),
            Err(e) => Ok(json!({ "ok": false, "error": e })),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = plain;
        Ok(json!({ "ok": false, "unsupported": true }))
    }
}

#[tauri::command]
pub async fn secret_decrypt(stored: String) -> Result<Value, Value> {
    if !stored.starts_with("enc:v1:") {
        // plaintext passthrough (same as the Electron handler)
        return Ok(json!({ "ok": true, "data": stored }));
    }
    #[cfg(windows)]
    {
        let blob = match B64.decode(&stored[7..]) {
            Ok(b) => b,
            Err(e) => return Ok(json!({ "ok": false, "error": e.to_string() })),
        };
        match dpapi::unprotect(&blob) {
            Ok(bytes) => Ok(json!({ "ok": true, "data": String::from_utf8_lossy(&bytes) })),
            Err(e) => Ok(json!({ "ok": false, "error": e })),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = stored;
        Ok(json!({ "ok": false, "error": "encryption unavailable" }))
    }
}
