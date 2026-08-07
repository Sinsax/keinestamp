use crate::three_assets;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tiny_http::{Header, Method, Response, Server};

const MAX_UPLOAD_SIZE: usize = 100 * 1024 * 1024;
const MAX_AUTH_FAILURES: u32 = 10;
const AUTH_WINDOW_SECS: u64 = 60;
const AUTH_BLOCK_SECS: u64 = 120;

// --- Logger ---

fn log_ts() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn log_info(tag: &str, msg: &str) {
    eprintln!("[{}] [INFO] [{}] {}", log_ts(), tag, msg);
}

fn log_warn(tag: &str, msg: &str) {
    eprintln!("[{}] [WARN] [{}] {}", log_ts(), tag, msg);
}

fn log_error(tag: &str, msg: &str) {
    eprintln!("[{}] [ERROR] [{}] {}", log_ts(), tag, msg);
}

fn request_ip(request: &tiny_http::Request) -> IpAddr {
    request.remote_addr().map(|sa| sa.ip()).unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

// --- Serve config ---

#[derive(Debug, Clone, Deserialize)]
pub struct ServeConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub deploy_token: Option<String>,
    pub web_root: PathBuf,
}

fn default_host() -> String { "0.0.0.0".to_string() }
fn default_port() -> u16 { 7799 }

pub fn load_config(path: &Path) -> Result<ServeConfig> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read serve config {:?}", path))?;
    let config: ServeConfig = toml::from_str(&content)
        .with_context(|| format!("failed to parse serve config {:?}", path))?;

    if config.deploy_token.is_none() {
        anyhow::bail!("serve.toml missing `deploy_token`");
    }
    if config.web_root.as_os_str().is_empty() {
        anyhow::bail!("serve.toml missing `web_root`");
    }

    Ok(config)
}

// --- Rate limiter ---

struct AttemptTracker {
    count: u32,
    window_start: Instant,
    blocked_until: Option<Instant>,
}

struct RateLimiter {
    attempts: Mutex<HashMap<IpAddr, AttemptTracker>>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            attempts: Mutex::new(HashMap::new()),
        }
    }

    fn check(&self, ip: &IpAddr) -> bool {
        let mut map = self.attempts.lock().unwrap();
        let now = Instant::now();

        map.retain(|_, tracker| {
            if let Some(blocked_until) = tracker.blocked_until {
                now < blocked_until
            } else if now.duration_since(tracker.window_start) > Duration::from_secs(AUTH_WINDOW_SECS) {
                false
            } else {
                true
            }
        });

        if let Some(tracker) = map.get(ip) {
            if let Some(blocked_until) = tracker.blocked_until {
                if now < blocked_until {
                    return false;
                }
            }
            if now.duration_since(tracker.window_start) > Duration::from_secs(AUTH_WINDOW_SECS) {
                map.remove(ip);
                return true;
            }
            if tracker.count >= MAX_AUTH_FAILURES {
                let count = tracker.count;
                let window_start = tracker.window_start;
                map.insert(
                    *ip,
                    AttemptTracker {
                        count,
                        window_start,
                        blocked_until: Some(now + Duration::from_secs(AUTH_BLOCK_SECS)),
                    },
                );
                return false;
            }
        }
        true
    }

    fn record_failure(&self, ip: &IpAddr) {
        let mut map = self.attempts.lock().unwrap();
        let now = Instant::now();

        let tracker = map.entry(*ip).or_insert(AttemptTracker {
            count: 0,
            window_start: now,
            blocked_until: None,
        });

        if now.duration_since(tracker.window_start) > Duration::from_secs(AUTH_WINDOW_SECS) {
            tracker.count = 0;
            tracker.window_start = now;
        }
        tracker.count += 1;
    }

    fn record_success(&self, ip: &IpAddr) {
        let mut map = self.attempts.lock().unwrap();
        map.remove(ip);
    }
}

// --- Auth ---

enum AuthResult {
    Authenticated,
    RateLimited,
    Unauthorized,
}

fn check_deploy_auth(
    request: &tiny_http::Request,
    deploy_token: Option<&str>,
    rate_limiter: &RateLimiter,
) -> AuthResult {
    let ip = request_ip(request);
    if !rate_limiter.check(&ip) {
        return AuthResult::RateLimited;
    }

    let auth_header = request.headers().iter().find(|h| h.field.equiv("Authorization"));
    let auth_value = match auth_header {
        Some(h) => h.value.as_str(),
        None => { rate_limiter.record_failure(&ip); return AuthResult::Unauthorized; }
    };

    if auth_value.starts_with("Bearer ") {
        let token = auth_value.trim_start_matches("Bearer ");
        if deploy_token.map_or(false, |t| t == token) {
            rate_limiter.record_success(&ip);
            return AuthResult::Authenticated;
        }
    }

    rate_limiter.record_failure(&ip);
    AuthResult::Unauthorized
}

fn unauthorized_response() -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string("401 Unauthorized")
        .with_status_code(401)
        .with_header(Header::from_bytes(&b"WWW-Authenticate"[..], &b"Bearer"[..]).unwrap())
}

// --- Cookie auth for browser ---

fn get_cookie<'a>(request: &'a tiny_http::Request, name: &str) -> Option<&'a str> {
    let cookie_header = request.headers().iter().find(|h| h.field.equiv("Cookie"))?;
    for pair in cookie_header.value.as_str().split(';') {
        let pair = pair.trim();
        if let Some(pos) = pair.find('=') {
            if pair[..pos].trim() == name {
                return Some(pair[pos + 1..].trim());
            }
        }
    }
    None
}

fn check_browser_static_auth(
    request: &tiny_http::Request,
    rate_limiter: &RateLimiter,
    project_name: &str,
    project_tokens: &RwLock<HashMap<String, String>>,
) -> AuthResult {
    let ip = request_ip(request);
    if !rate_limiter.check(&ip) {
        return AuthResult::RateLimited;
    }

    let auth_header = request.headers().iter().find(|h| h.field.equiv("Authorization"));

    if let Some(h) = auth_header {
        let value = h.value.as_str();
        if value.starts_with("Bearer ") {
            let token = value.trim_start_matches("Bearer ");
            if project_tokens.read().unwrap().get(project_name).map_or(false, |t| t == token) {
                rate_limiter.record_success(&ip);
                return AuthResult::Authenticated;
            }
            rate_limiter.record_failure(&ip);
            return AuthResult::Unauthorized;
        }
    }

    if let Some(cookie_token) = get_cookie(request, "keinestamp_token") {
        if project_tokens.read().unwrap().get(project_name).map_or(false, |t| t == cookie_token) {
            rate_limiter.record_success(&ip);
            return AuthResult::Authenticated;
        }
    }

    rate_limiter.record_failure(&ip);
    AuthResult::Unauthorized
}

// --- Login page ---

fn login_page_html(project_name: &str) -> String {
    format!(r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width,initial-scale=1.0">
<title>Keinestamp 登录</title>
<script>document.documentElement.dataset.theme = localStorage.getItem('keinestamp_web_theme') === 'night' ? 'night' : 'day';</script>
<style>
:root{{
--bg:#f4f6f8;--surface:#ffffff;--border:#e3e7ed;--text:#1e2833;--text-dim:#6b7684;
--accent:#d94747;--accent-hover:#c63b3b;--accent-soft:#fbeded;
--shadow-lg:0 16px 48px rgba(30,40,51,0.18);
}}
[data-theme="night"]{{
--bg:#141d18;--surface:#1b2620;--border:#3b4f45;--text:#f4faf6;--text-dim:#bccac4;
--accent:#ec6262;--accent-hover:#d94f4f;--accent-soft:#4a2b2d;
--shadow-lg:0 16px 48px rgba(0,0,0,0.55);
}}
*{{box-sizing:border-box}}
body{{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"PingFang SC","Microsoft YaHei",sans-serif;display:flex;justify-content:center;align-items:center;min-height:100vh;margin:0;background:var(--bg);color:var(--text)}}
.card{{background:var(--surface);border:1px solid var(--border);padding:40px 36px 32px;border-radius:14px;box-shadow:var(--shadow-lg);text-align:center;width:340px}}
h1{{font-size:20px;margin:0 0 4px;font-weight:700;color:var(--text);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}
.sub{{font-size:13px;color:var(--text-dim);margin-bottom:24px}}
input{{width:100%;padding:10px 14px;border:1px solid var(--border);border-radius:8px;background:var(--surface);color:var(--text);font-size:14px;outline:none;transition:border-color .15s,box-shadow .15s}}
input:focus{{border-color:var(--accent);box-shadow:0 0 0 3px color-mix(in srgb,var(--accent) 14%,transparent)}}
button{{margin-top:16px;padding:10px 32px;border:none;border-radius:8px;background:var(--accent);color:#fff;font-size:14px;font-weight:600;cursor:pointer;width:100%;transition:background .15s}}
button:hover{{background:var(--accent-hover)}}
.error{{color:var(--accent);font-size:13px;margin-top:12px;display:none}}
</style>
<link rel="icon" href="data:image/png;base64,{favicon}">
</head>
<body>
<div class="card">
  <h1>{project}</h1>
  <div class="sub">输入访问令牌以查看时间线</div>
  <form method="post" action="/{project}/login">
    <input type="password" name="token" placeholder="访问令牌" required autofocus id="token-input" />
    <button type="submit">确认</button>
    <div class="error" id="error">令牌无效</div>
  </form>
</div>
<script>
(function(){{
  var key = 'keinestamp_token_{project}';
  var saved = localStorage.getItem(key);
  if (saved) {{
    document.getElementById('token-input').value = saved;
  }}
  var url = new URL(window.location.href);
  if (url.searchParams.has('error')) document.getElementById('error').style.display='block';
}})();
</script>
</body>
</html>"##, project = project_name, favicon = crate::three_assets::logo_favicon_b64())
}

fn serve_login_page(request: tiny_http::Request, project_name: &str) -> Result<()> {
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
    let response = Response::from_string(login_page_html(project_name)).with_header(hdr);
    request.respond(response)?;
    Ok(())
}

fn handle_index(request: tiny_http::Request) -> Result<()> {
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
    let response = Response::from_string(index_page_html()).with_header(hdr);
    request.respond(response)?;
    Ok(())
}

fn index_page_html() -> String {
    format!(
        r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width,initial-scale=1.0">
<script>document.documentElement.dataset.theme = localStorage.getItem('keinestamp_web_theme') === 'night' ? 'night' : 'day';</script>
<link rel="icon" href="data:image/png;base64,{favicon}">
<title>Keinestamp</title>
<style>
:root{{
--bg:#f4f6f8;--surface:#ffffff;--border:#e3e7ed;--text:#1e2833;--text-dim:#6b7684;
--accent:#d94747;--accent-hover:#c63b3b;
--ice:#7fa8ce;--ze:#3e6b52;
--shadow-lg:0 16px 48px rgba(30,40,51,0.18);
}}
[data-theme="night"]{{
--bg:#141d18;--surface:#1b2620;--border:#3b4f45;--text:#f4faf6;--text-dim:#bccac4;
--accent:#ec6262;--accent-hover:#d94f4f;
--ice:#c3ecd4;--ze:#63b58b;
--shadow-lg:0 16px 48px rgba(0,0,0,0.55);
}}
*{{box-sizing:border-box}}
body{{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"PingFang SC","Microsoft YaHei",sans-serif;margin:0;min-height:100vh;background:var(--bg);color:var(--text);overflow:hidden;animation:fade-in .5s ease;cursor:default}}
@keyframes fade-in{{from{{opacity:0}}to{{opacity:1}}}}
.glow{{position:fixed;border-radius:50%;pointer-events:none;filter:blur(70px)}}
.glow-tl{{width:380px;height:380px;left:-130px;top:-130px;background:color-mix(in srgb,var(--accent) 9%,transparent)}}
.glow-br{{width:440px;height:440px;right:-150px;bottom:-150px;background:color-mix(in srgb,var(--ice) 9%,transparent)}}
.brand{{position:fixed;top:22px;left:26px;font-size:12px;font-weight:600;letter-spacing:2px;color:var(--text-dim);opacity:.8}}
.stage{{min-height:100vh;display:flex;flex-direction:column;align-items:center;justify-content:center;position:relative}}
#moon{{width:150px;height:150px;filter:drop-shadow(0 8px 24px color-mix(in srgb,var(--text) 18%,transparent))}}
.bow-wrap{{margin-top:-2px;display:flex;flex-direction:column;align-items:center}}
.bow-svg{{width:150px;height:62px;display:block}}
.connector{{width:2px;height:18px;background:linear-gradient(to bottom,color-mix(in srgb,var(--accent) 40%,transparent),var(--accent))}}
.moon-info{{margin-top:18px;font-size:13px;color:var(--text-dim);letter-spacing:1px}}
.moon-info b{{color:var(--text);font-weight:600}}
.hint{{position:fixed;right:24px;bottom:20px;font-size:11px;color:var(--text-dim);opacity:.55;letter-spacing:1px;animation:bob 3s ease-in-out infinite}}
@keyframes bob{{0%,100%{{transform:translateY(0)}}50%{{transform:translateY(-4px)}}}}
.quote{{position:fixed;pointer-events:none;font-size:14px;color:var(--text);background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:8px 14px;box-shadow:var(--shadow-lg);transform:translate(-50%,-110%);opacity:0;transition:opacity .3s ease,transform .3s ease;z-index:10;white-space:nowrap;max-width:70vw}}
.quote.show{{opacity:1;transform:translate(-50%,-120%)}}
.dot{{position:fixed;width:10px;height:10px;border-radius:50%;background:var(--accent);mix-blend-mode:multiply;pointer-events:none;z-index:5}}
[data-theme="night"] .dot{{mix-blend-mode:screen}}
</style>
</head>
<body>
<div class="glow glow-tl"></div>
<div class="glow glow-br"></div>
<div class="brand">KEINESTAMP</div>
<div class="dot" id="dot"></div>
<div class="quote" id="quote"></div>
<main class="stage">
  <canvas id="moon" width="150" height="150"></canvas>
  <div class="bow-wrap">
    <div class="connector"></div>
    <svg class="bow-svg" viewBox="0 0 150 62" xmlns="http://www.w3.org/2000/svg">
      <path d="M75 30 C 55 4, 12 8, 12 30 C 12 52, 55 56, 75 30Z" fill="var(--accent)"/>
      <path d="M75 30 C 95 4, 138 8, 138 30 C 138 52, 95 56, 75 30Z" fill="var(--accent)"/>
      <rect x="67" y="21" width="16" height="18" rx="5" fill="var(--accent-hover)"/>
      <path d="M12 30 C 2 24, -2 40, 6 50" stroke="var(--ice)" stroke-width="2" fill="none" opacity="0.65"/>
      <path d="M138 30 C 148 24, 152 40, 144 50" stroke="var(--ze)" stroke-width="2" fill="none" opacity="0.65"/>
    </svg>
  </div>
  <div class="moon-info"><b id="phaseName">—</b> · <span>d</span><b id="phaseAge">—</b></div>
</main>
<div class="hint">✦ 点一下页面</div>
<script>
(function(){{
  var synodic = 29.53058867;
  var ref = Date.UTC(2000,0,6,18,14);
  var age = ((Date.now() - ref) % (synodic*864e5) + synodic*864e5) % (synodic*864e5) / 864e5;
  var p = age / synodic;
  var name = age < 1.8 ? '新月' : age < 5.5 ? '娥眉月' : age < 9.2 ? '上弦月' : age < 12.7 ? '盈凸月' : age < 16.4 ? '满月' : age < 20.1 ? '亏凸月' : age < 23.8 ? '下弦月' : age < 27.5 ? '残月' : '新月';
  document.getElementById('phaseName').textContent = name;
  document.getElementById('phaseAge').textContent = age.toFixed(1);

  function drawMoon(phase) {{
    var cv = document.getElementById('moon');
    var ctx = cv.getContext('2d');
    var cs = getComputedStyle(document.documentElement);
    var light = cs.getPropertyValue('--text').trim() || '#1e2833';
    var dark = cs.getPropertyValue('--bg').trim() || '#f4f6f8';
    var border = cs.getPropertyValue('--border').trim() || '#e3e7ed';
    var R = 68, xc = 75, yc = 75;
    ctx.clearRect(0, 0, 150, 150);
    ctx.beginPath();
    ctx.arc(xc, yc, R, 0, Math.PI*2);
    ctx.fillStyle = light;
    ctx.fill();
    ctx.lineWidth = 2;
    ctx.strokeStyle = border;
    ctx.stroke();
    ctx.beginPath();
    var t = 2 * Math.PI * phase;
    var rx = R * Math.sin(t);
    if (phase < 0.5) {{
      var tx = xc + R * Math.cos(t);
      ctx.moveTo(tx, yc - R);
      ctx.ellipse(tx, yc, rx, R, 0, -Math.PI/2, Math.PI/2);
      ctx.arc(xc, yc, R, Math.PI/2, -Math.PI/2, true);
    }} else {{
      var tx = xc - R * Math.cos(t);
      ctx.moveTo(tx, yc - R);
      ctx.ellipse(tx, yc, rx, R, 0, Math.PI*1.5, Math.PI/2, true);
      ctx.arc(xc, yc, R, Math.PI/2, -Math.PI/2, false);
    }}
    ctx.closePath();
    ctx.fillStyle = dark;
    ctx.fill();
  }}
  drawMoon(p);

  var quotes = [
    '模型不改个十版，都不好意思叫建模',
    '又是满月，记得休息，别熬成白泽',
    '今天也好好记录进度了吗？',
    '撤回是悔恨，提交是勇气',
    '贴图一时爽，UV 火葬场',
    '这个版本一定没问题的……大概',
    '进度不一定有，记录一定要有',
    '满月夜的代码总比白天靠谱（并没有）',
    '夜已深，进度条还差一点',
    '好版本都是记录出来的，不是猜出来的',
    '时间线不会说谎，只有你的进度会说谎',
  ];
  document.addEventListener('click', function(e){{
    var q = document.getElementById('quote');
    q.textContent = quotes[Math.floor(Math.random()*quotes.length)];
    q.style.left = e.clientX + 'px';
    q.style.top = e.clientY + 'px';
    q.classList.add('show');
    clearTimeout(q._t);
    q._t = setTimeout(function(){{ q.classList.remove('show'); }}, 1600);
  }});

  var dot = document.getElementById('dot');
  var mx = -100, my = -100, dx = -100, dy = -100;
  document.addEventListener('mousemove', function(e){{
    mx = e.clientX; my = e.clientY;
    if (dx < -50) {{ dx = mx; dy = my; }}
  }});
  (function loop(){{
    dx += (mx - dx) * 0.12;
    dy += (my - dy) * 0.12;
    dot.style.left = dx + 'px';
    dot.style.top = dy + 'px';
    requestAnimationFrame(loop);
  }})();
}})();
</script>
</body>
</html>"##,
        favicon = crate::three_assets::logo_favicon_b64()
    )
}

pub fn sanitize_project_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect()
}

fn versions_path(web_root: &Path) -> PathBuf {
    web_root.join(".versions.json")
}

fn load_versions(web_root: &Path) -> HashMap<String, u64> {
    std::fs::read_to_string(versions_path(web_root))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_versions(web_root: &Path, versions: &HashMap<String, u64>) {
    if let Ok(json) = serde_json::to_string(versions) {
        let path = versions_path(web_root);
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn handle_version(
    request: tiny_http::Request,
    project_name: &str,
    web_versions: &RwLock<HashMap<String, u64>>,
) -> Result<()> {
    let count = web_versions.read().unwrap().get(project_name).copied();
    let body = match count {
        Some(n) => format!(r#"{{"count":{}}}"#, n),
        None => r#"{"count":null}"#.to_string(),
    };
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let response = Response::from_string(body).with_header(hdr);
    request.respond(response)?;
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                out.push(byte as char);
            } else {
                out.push('%');
                out.push_str(&hex);
            }
        } else if c == '+' {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn handle_login_post(
    mut request: tiny_http::Request,
    project_name: &str,
    project_tokens: &RwLock<HashMap<String, String>>,
) -> Result<()> {
    let ip = request_ip(&request);
    let mut body = String::new();
    request.as_reader().read_to_string(&mut body)?;

    let token = body
        .split('&')
        .find_map(|pair| {
            let mut parts = pair.splitn(2, '=');
            if parts.next()? == "token" { Some(parts.next().unwrap_or("")) } else { None }
        })
        .unwrap_or("");
    let decoded = percent_decode(token);

    let is_valid = project_tokens.read().unwrap().get(project_name).map_or(false, |t| t == &decoded);

    if is_valid {
        log_info("LOGIN", &format!("{} project={} → success", ip, project_name));
        let set_cookie = format!("keinestamp_token={}; Path=/{}/; HttpOnly; SameSite=Lax", decoded, project_name);
        let redirect = Response::from_string("")
            .with_status_code(302)
            .with_header(Header::from_bytes(&b"Location"[..], format!("/{}/", project_name).as_bytes().to_vec()).unwrap())
            .with_header(Header::from_bytes(&b"Set-Cookie"[..], set_cookie.as_bytes()).unwrap());
        request.respond(redirect)?;
    } else {
        log_warn("LOGIN", &format!("{} project={} → failed", ip, project_name));
        let redirect = Response::from_string("")
            .with_status_code(302)
            .with_header(Header::from_bytes(&b"Location"[..], format!("/{}/login?error=1", project_name).as_bytes().to_vec()).unwrap());
        request.respond(redirect)?;
    }
    Ok(())
}

/// Generate a reasonably random hex token (not cryptographically secure, sufficient for LAN use)
pub fn generate_token() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let a = now as u64;
    let b = (pid as u64).wrapping_mul(0x9e3779b97f4a7c15);
    format!("{:016x}{:016x}", a ^ b, a.wrapping_mul(6364136223846793005) ^ b.rotate_left(17))
}

/// Auto-generate `serve.toml` with random tokens when none exists
pub fn auto_generate_config(path: &Path, port: u16, host: &str, web_root: &Path) -> Result<ServeConfig> {
    let dt = generate_token();
    let canonical_root = std::fs::canonicalize(web_root)
        .unwrap_or_else(|_| web_root.to_path_buf());
    let config_toml = format!(
        r#"host = "{}"
port = {}
deploy_token = "{}"
web_root = "{}"
"#,
        host, port, dt,
        canonical_root.to_string_lossy().replace('\\', "\\\\")
    );
    std::fs::write(&path, &config_toml)
        .with_context(|| format!("failed to write auto-generated serve config to {:?}", path))?;
    let config = load_config(path)?;
    let path_str = path.display().to_string();
    let root_str = canonical_root.display().to_string();
    log_info("SETUP", &format!("First run — auto-generated serve.toml at {:?}", path_str));
    log_info("SETUP", &format!("Deploy Token (for app): {}", dt));
    log_info("SETUP", &format!("Web URL: http://{}:{}/<项目名>", host, port));
    log_info("SETUP", &format!("Deploy directory: {} (per project)", root_str));
    log_info("SETUP", "Access tokens are set per-project via GUI and stored on the server during deploy.");
    Ok(config)
}

// --- Server start ---

pub fn start(config: ServeConfig) -> Result<()> {
    let addr = format!("{}:{}", config.host, config.port);
    let server = Server::http(&addr)
        .map_err(|e| anyhow::anyhow!("failed to start server on {}: {}", addr, e))?;

    let web_root = config.web_root.clone();
    let deploy_token = config.deploy_token.clone();

    let three_dir = web_root.join("_three");
    if let Err(e) = three_assets::ensure_threejs(&three_dir) {
        log_error("STARTUP", &format!("failed to generate shared three.js: {}", e));
    } else {
        log_info("STARTUP", "shared three.js assets ready");
    }

    log_info("STARTUP", &format!("Keinestamp serve listening on http://{}", addr));
    log_warn("STARTUP", "HTTP mode — data is sent in plaintext.");
    log_warn("STARTUP", "For production, put behind Caddy/nginx with HTTPS.");
    log_info("STARTUP", &format!("  {} (deploy token)", web_root.display()));

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let last_update = Arc::new(AtomicU64::new(now));
    let project_tokens: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::new()));
    let project_ids: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::new()));
    let web_versions: Arc<RwLock<HashMap<String, u64>>> = Arc::new(RwLock::new(load_versions(&web_root)));
    let rate_limiter = Arc::new(RateLimiter::new());

    for request in server.incoming_requests() {
        let rl = rate_limiter.clone();
        let dt = deploy_token.clone();
        let pt = project_tokens.clone();
        let pi = project_ids.clone();
        let wv = web_versions.clone();
        let wr = web_root.clone();
        let lu = last_update.clone();
        let method = request.method().clone();
        let url = request.url().to_string();
        let req_ip = request_ip(&request);

        // /health
        if url == "/health" && method == Method::Get {
            let auth = check_deploy_auth(&request, dt.as_deref(), &rl);
            match auth {
                AuthResult::Authenticated => {
                    if let Err(e) = handle_health(request, &lu) {
                        log_error("HEALTH", &format!("{} {}", req_ip, e));
                    }
                }
                AuthResult::RateLimited => {
                    log_warn("AUTH", &format!("{} rate limited on /health", req_ip));
                    let _ = request.respond(Response::from_string("429 Too Many Requests").with_status_code(429));
                }
                AuthResult::Unauthorized => {
                    log_warn("AUTH", &format!("{} unauthorized on /health", req_ip));
                    let _ = request.respond(unauthorized_response());
                }
            }
            continue;
        }

        // /upload
        if url == "/upload" && method == Method::Post {
            let auth = check_deploy_auth(&request, dt.as_deref(), &rl);
            match auth {
                AuthResult::Authenticated => {
                    if let Err(e) = handle_upload(request, &wr, &lu, &pt, &pi, &wv) {
                        log_error("DEPLOY", &format!("{} {}", req_ip, e));
                    }
                }
                AuthResult::RateLimited => {
                    log_warn("AUTH", &format!("{} rate limited on /upload", req_ip));
                    let _ = request.respond(Response::from_string("429 Too Many Requests").with_status_code(429));
                }
                AuthResult::Unauthorized => {
                    log_warn("AUTH", &format!("{} unauthorized on /upload", req_ip));
                    let _ = request.respond(unauthorized_response());
                }
            }
            continue;
        }

        // Root homepage
        if (url == "/" || url.is_empty()) && method == Method::Get {
            if let Err(e) = handle_index(request) {
                log_error("INDEX", &format!("{} {}", req_ip, e));
            }
            continue;
        }

        // Browser routes
        let trimmed = url.trim_start_matches('/');
        let slash_pos = trimmed.find('/');
        let (project_name, rest) = match slash_pos {
            Some(pos) => (&trimmed[..pos], &trimmed[pos..]),
            None => (trimmed, "/"),
        };

        if project_name.is_empty() || !project_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            let _ = request.respond(Response::from_string("404 Not Found").with_status_code(404));
            continue;
        }

        let route_path = if rest.is_empty() { "/" } else { rest };

        if route_path == "/version" && method == Method::Get {
            let auth = check_deploy_auth(&request, dt.as_deref(), &rl);
            match auth {
                AuthResult::Authenticated => {
                    if let Err(e) = handle_version(request, project_name, &wv) {
                        log_error("VERSION", &format!("{} {}", req_ip, e));
                    }
                }
                AuthResult::RateLimited => {
                    log_warn("AUTH", &format!("{} rate limited on /version", req_ip));
                    let _ = request.respond(Response::from_string("429 Too Many Requests").with_status_code(429));
                }
                AuthResult::Unauthorized => {
                    log_warn("AUTH", &format!("{} unauthorized on /version", req_ip));
                    let _ = request.respond(unauthorized_response());
                }
            }
            continue;
        }

        if route_path == "/login" && method == Method::Get {
            if let Err(e) = serve_login_page(request, project_name) {
                log_error("LOGIN", &format!("{} serve_login_page: {}", req_ip, e));
            }
        } else if route_path == "/login" && method == Method::Post {
            if let Err(e) = handle_login_post(request, project_name, &pt) {
                log_error("LOGIN", &format!("{} handle_login_post: {}", req_ip, e));
            }
        } else {
            let auth = check_browser_static_auth(&request, &rl, project_name, &pt);
            match auth {
                AuthResult::Authenticated => {
                    if let Err(e) = handle_static(request, &wr, project_name) {
                        log_error("ACCESS", &format!("{} handle_static: {}", req_ip, e));
                    }
                }
                AuthResult::RateLimited => {
                    log_warn("AUTH", &format!("{} rate limited on project '{}'", req_ip, project_name));
                    let _ = request.respond(Response::from_string("429 Too Many Requests").with_status_code(429));
                }
                AuthResult::Unauthorized => {
                    let is_browser = request.headers().iter()
                        .find(|h| h.field.equiv("Accept"))
                        .map(|h| h.value.as_str().contains("text/html"))
                        .unwrap_or(false);
                    if is_browser && method == Method::Get {
                        log_info("AUTH", &format!("{} unauthorized → login page (project='{}')", req_ip, project_name));
                        if let Err(e) = serve_login_page(request, project_name) {
                            log_error("LOGIN", &format!("{} serve_login_page: {}", req_ip, e));
                        }
                    } else {
                        log_warn("AUTH", &format!("{} unauthorized on project '{}'", req_ip, project_name));
                        let _ = request.respond(unauthorized_response());
                    }
                }
            }
        }
    }

    Ok(())
}

// --- Request handlers ---

fn handle_health(
    request: tiny_http::Request,
    last_update: &AtomicU64,
) -> Result<()> {
    let ip = request_ip(&request);
    let ts = last_update.load(Ordering::Relaxed);
    let body = format!(r#"{{"status":"ok","lastUpdate":{}}}"#, ts);
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let response = Response::from_string(body).with_header(hdr);
    log_info("HEALTH", &format!("{} → 200", ip));
    request.respond(response)?;
    Ok(())
}

fn handle_upload(
    mut request: tiny_http::Request,
    web_root: &Path,
    last_update: &AtomicU64,
    project_tokens: &RwLock<HashMap<String, String>>,
    project_ids: &RwLock<HashMap<String, String>>,
    web_versions: &RwLock<HashMap<String, u64>>,
) -> Result<()> {
    let ip = request_ip(&request);
    let mut body = Vec::new();
    request
        .as_reader()
        .take(MAX_UPLOAD_SIZE as u64)
        .read_to_end(&mut body)
        .context("failed to read upload body")?;
    let size = body.len();

    if size >= MAX_UPLOAD_SIZE {
        log_warn("DEPLOY", &format!("{} payload too large ({} bytes)", ip, size));
        let response = Response::from_string("payload too large").with_status_code(413);
        request.respond(response)?;
        return Ok(());
    }

    if body.is_empty() {
        log_warn("DEPLOY", &format!("{} empty body", ip));
        let response = Response::from_string("empty body").with_status_code(400);
        request.respond(response)?;
        return Ok(());
    }

    let project_name_raw = request.headers().iter()
        .find(|h| h.field.equiv("X-Project-Name"))
        .map(|h| h.value.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown");
    let project_name = sanitize_project_name(project_name_raw);

    if project_name.is_empty() {
        log_warn("DEPLOY", &format!("{} invalid project name", ip));
        let response = Response::from_string("invalid project name").with_status_code(400);
        request.respond(response)?;
        return Ok(());
    }

    // Conflict check: verify project_id matches
    let project_id = request.headers().iter()
        .find(|h| h.field.equiv("X-Project-Id"))
        .map(|h| h.value.as_str())
        .unwrap_or("");
    {
        let ids = project_ids.read().unwrap();
        if let Some(stored_id) = ids.get(&project_name) {
            if stored_id != project_id {
                log_warn("DEPLOY", &format!("{} project='{}' conflict: project_id mismatch", ip, project_name));
                let response = Response::from_string("409 Conflict: project_id mismatch").with_status_code(409);
                request.respond(response)?;
                return Ok(());
            }
        }
    }
    if !project_id.is_empty() {
        project_ids.write().unwrap().insert(project_name.clone(), project_id.to_string());
    }

    if let Some(access_token) = request.headers().iter()
        .find(|h| h.field.equiv("X-Access-Token"))
        .map(|h| h.value.as_str())
        .filter(|v| !v.is_empty())
    {
        project_tokens.write().unwrap().insert(project_name.clone(), access_token.to_string());
        log_info("DEPLOY", &format!("{} project={} stored access_token", ip, project_name));
    }

    log_info("DEPLOY", &format!("{} project={} size={} bytes", ip, project_name, size));

    // Deploy into web_root/<project_name>/ for per-project isolation
    let deploy_dir = web_root.join(&project_name);
    std::fs::create_dir_all(&deploy_dir).context("failed to create deploy dir")?;

    let tmp_parent = deploy_dir
        .parent()
        .unwrap_or(Path::new("."));
    let tmp_dir = tmp_parent.join(format!(".keinestamp-tmp.{}", std::process::id()));
    let bak_dir = tmp_parent.join(format!(".keinestamp-bak.{}", std::process::id()));

    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).context("failed to create temp dir")?;

    let cursor = std::io::Cursor::new(&body);
    let mut archive = match zip::ZipArchive::new(cursor) {
        Ok(a) => a,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            log_warn("DEPLOY", &format!("{} invalid zip: {}", ip, e));
            let msg = format!("invalid zip: {}", e);
            let response = Response::from_string(msg).with_status_code(400);
            request.respond(response)?;
            return Ok(());
        }
    };

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let entry_path = file.mangled_name();
        let path_str = entry_path.to_string_lossy();
        if path_str.contains("..") {
            continue;
        }
        let dest = tmp_dir.join(&entry_path);

        let canonical_tmp = tmp_dir.canonicalize().unwrap_or_else(|_| tmp_dir.to_path_buf());
        if let Some(parent) = dest.parent() {
            if let Ok(canonical_parent) = parent.canonicalize() {
                if !canonical_parent.starts_with(&canonical_tmp) {
                    continue;
                }
            }
        }

        if file.is_dir() {
            std::fs::create_dir_all(&dest)?;
        } else {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&dest)?;
            if let Err(e) = std::io::copy(&mut file, &mut out) {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                let msg = format!("extract error at entry {}: {}", i, e);
                log_error("DEPLOY", &format!("{} extract error: {}", ip, msg));
                let response = Response::from_string(msg).with_status_code(500);
                request.respond(response)?;
                return Ok(());
            }
        }
    }

    let web_exists = deploy_dir.exists();
    if web_exists {
        let _ = std::fs::remove_dir_all(&bak_dir);
        if let Err(e) = std::fs::rename(&deploy_dir, &bak_dir) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            let msg = format!("failed to swap directories: {}", e);
            log_error("DEPLOY", &format!("{} {}", ip, msg));
            let response = Response::from_string(msg).with_status_code(500);
            request.respond(response)?;
            return Ok(());
        }
    }

    if let Err(e) = std::fs::rename(&tmp_dir, &deploy_dir) {
        if web_exists {
            let _ = std::fs::rename(&bak_dir, &deploy_dir);
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let msg = format!("failed to finalize update: {}", e);
        log_error("DEPLOY", &format!("{} {}", ip, msg));
        let response = Response::from_string(msg).with_status_code(500);
        request.respond(response)?;
        return Ok(());
    }

    let _ = std::fs::remove_dir_all(&bak_dir);

    last_update.store(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        Ordering::Relaxed,
    );

    log_info("DEPLOY", &format!("{} project={} → 200 /{}", ip, project_name, project_name));

    let client_count = request.headers().iter()
        .find(|h| h.field.equiv("X-Web-Count"))
        .and_then(|h| h.value.as_str().parse::<u64>().ok());
    if let Some(count) = client_count {
        web_versions.write().unwrap().insert(project_name.clone(), count);
        let snapshot = web_versions.read().unwrap().clone();
        save_versions(web_root, &snapshot);
    }

    let body = format!(r#"{{"status":"ok","prefix":"/{}"}}"#, project_name);
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let response = Response::from_string(body).with_header(hdr);
    request.respond(response)?;
    Ok(())
}

pub(crate) fn mime_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}

fn handle_static(request: tiny_http::Request, web_root: &Path, project_name: &str) -> Result<()> {
    let ip = request_ip(&request);
    let method = request.method().to_string();
    let raw_path = request.url().to_string();
    let prefix_path = format!("/{}", project_name);
    let without_prefix = raw_path.strip_prefix(&prefix_path).unwrap_or(&raw_path);
    let clean_path = if without_prefix == "/" || without_prefix.is_empty() {
        "index.html".to_string()
    } else {
        without_prefix.trim_start_matches('/').to_string()
    };

    let serve_dir = web_root.join(project_name);
    let shared_three = web_root.join("_three");
    let access_msg = format!("{} {} {} → ", ip, method, raw_path);

    let (file_path, canonical_base) = if let Some(three_rel) = clean_path.strip_prefix("three/") {
        (shared_three.join(three_rel), shared_three)
    } else {
        (serve_dir.join(&clean_path), serve_dir.clone())
    };

    let canonical_web_root = canonical_base
        .canonicalize()
        .unwrap_or_else(|_| canonical_base.to_path_buf());
    if file_path.exists() {
        if let Ok(canonical_file) = file_path.canonicalize() {
            if !canonical_file.starts_with(&canonical_web_root) {
                log_warn("ACCESS", &format!("{}403", access_msg));
                let response = Response::from_string("403 Forbidden").with_status_code(403);
                request.respond(response)?;
                return Ok(());
            }
        }
    }

    if file_path.exists() && file_path.is_file() {
        match std::fs::read(&file_path) {
            Ok(content) => {
                let mime = mime_type(&file_path);
                let hdr = Header::from_bytes(&b"Content-Type"[..], mime.as_bytes()).unwrap();
                let response = Response::from_data(content).with_header(hdr);
                log_info("ACCESS", &format!("{}200 ({})", access_msg, mime));
                request.respond(response)?;
            }
            Err(e) => {
                log_error("ACCESS", &format!("{}500: {}", access_msg, e));
                let body = format!("500 Internal Server Error: {}", e);
                let response = Response::from_string(body).with_status_code(500);
                request.respond(response)?;
            }
        }
    } else {
        let fallback = serve_dir.join("index.html");
        if fallback.exists() {
            match std::fs::read(&fallback) {
                Ok(content) => {
                    let mime = mime_type(&fallback);
                    let hdr =
                        Header::from_bytes(&b"Content-Type"[..], mime.as_bytes()).unwrap();
                    let response = Response::from_data(content).with_header(hdr);
                    log_info("ACCESS", &format!("{}200 → index.html ({})", access_msg, mime));
                    request.respond(response)?;
                }
                Err(_) => {
                    log_info("ACCESS", &format!("{}404 (fallback read error)", access_msg));
                    let response = Response::from_string("404 Not Found").with_status_code(404);
                    request.respond(response)?;
                }
            }
        } else {
            log_info("ACCESS", &format!("{}404", access_msg));
            let response = Response::from_string("404 Not Found").with_status_code(404);
            request.respond(response)?;
        }
    }

    Ok(())
}

pub fn serve_local(web_root: &Path, port_tx: std::sync::mpsc::Sender<u16>) -> Result<()> {
    let canonical_web = web_root.canonicalize().unwrap_or_else(|_| web_root.to_path_buf());
    for port in 47799u16..47810 {
        let addr = format!("127.0.0.1:{}", port);
        let Ok(server) = Server::http(&addr) else { continue };
        let _ = port_tx.send(port);
        for request in server.incoming_requests() {
            let url = request.url().to_string();
            let clean_path = if url == "/" || url.is_empty() {
                "index.html".to_string()
            } else {
                url.trim_start_matches('/').to_string()
            };
            let file_path = web_root.join(&clean_path);
            if file_path.exists() && file_path.is_file() {
                if let Ok(canonical_file) = file_path.canonicalize() {
                    if !canonical_file.starts_with(&canonical_web) {
                        let _ = request.respond(Response::from_string("403").with_status_code(403));
                        continue;
                    }
                }
                match std::fs::read(&file_path) {
                    Ok(content) => {
                        let mime = mime_type(&file_path);
                        let hdr = Header::from_bytes(&b"Content-Type"[..], mime.as_bytes()).unwrap();
                        let response = Response::from_data(content).with_header(hdr);
                        let _ = request.respond(response);
                    }
                    Err(_) => {
                        let _ = request.respond(Response::from_string("500").with_status_code(500));
                    }
                }
            } else {
                let _ = request.respond(Response::from_string("404").with_status_code(404));
            }
        }
        return Ok(());
    }
    anyhow::bail!("no available port for local server")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_project_name_filters_unicode() {
        assert_eq!(sanitize_project_name("33_示例项目_新1皮"), "33__1");
        assert_eq!(sanitize_project_name("示例项目"), "");
        assert_eq!(sanitize_project_name("My-Proj_2"), "My-Proj_2");
        assert_eq!(sanitize_project_name(&"a".repeat(80)), "a".repeat(64));
    }

    #[test]
    fn login_page_has_theme_and_project() {
        let html = login_page_html("my_proj");
        assert!(html.contains("data-theme"));
        assert!(html.contains("keinestamp_web_theme"));
        assert!(html.contains("my_proj"));
        assert!(html.contains("--accent"));
        assert!(!html.contains("<svg"), "web logo should be removed");
        assert!(html.contains("输入访问令牌以查看时间线"));
    }

    #[test]
    fn index_page_has_brand_and_features() {
        let html = index_page_html();
        assert!(html.contains("KEINESTAMP"));
        assert!(html.contains("data-theme"));
        assert!(html.contains("keinestamp_web_theme"));
        assert!(html.contains("data:image/png;base64,"), "favicon embedded");
        assert!(html.contains("bow-svg"), "red bow present");
        assert!(html.contains("phaseName"), "moon phase name present");
        assert!(html.contains("drawMoon"), "real moon phase canvas present");
        assert!(html.contains("quotes"), "click quotes present");
        assert!(html.contains("mix-blend-mode"), "cursor dot present");
        assert!(!html.contains("card-icon"), "no generic feature cards");
        assert!(!html.contains("tagline"), "no tagline text element");
    }

    #[test]
    fn log_ts_formats_current_date() {
        let ts = log_ts();
        assert!(
            ts.len() == 19 && ts.chars().nth(4) == Some('-') && ts.chars().nth(10) == Some(' '),
            "unexpected format: {}",
            ts
        );
        let year = ts[..4].parse::<i32>().unwrap();
        assert!(year >= 2025, "year out of range: {}", ts);
    }

    #[test]
    fn versions_roundtrip() {
        let dir = std::env::temp_dir().join(format!("keinestamp_versions_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut map: HashMap<String, u64> = HashMap::new();
        map.insert("proj_a".to_string(), 3);
        map.insert("proj_b".to_string(), 0);
        save_versions(&dir, &map);
        let loaded = load_versions(&dir);
        assert_eq!(loaded.get("proj_a"), Some(&3));
        assert_eq!(loaded.get("proj_b"), Some(&0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn versions_load_missing_is_empty() {
        let dir = std::env::temp_dir().join(format!("keinestamp_versions_missing_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load_versions(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_load_config() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("keinestamp_test_serve_{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let config_path = dir.join("serve.toml");
        std::fs::write(&config_path, r#"
host = "127.0.0.1"
port = 8888
deploy_token = "abc123"
web_root = "/tmp/web"
"#)?;
        let config = load_config(&config_path)?;
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 8888);
        assert_eq!(config.deploy_token.as_deref(), Some("abc123"));
        assert_eq!(config.web_root, Path::new("/tmp/web"));
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn test_load_config_no_token_fails() {
        let dir = std::env::temp_dir().join(format!("keinestamp_test_serve_notok_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("serve.toml");
        std::fs::write(&config_path, r#"
web_root = "/tmp/web"
"#).unwrap();
        let result = load_config(&config_path);
        assert!(result.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_rate_limiter() {
        let rl = RateLimiter::new();
        let ip: IpAddr = "192.168.1.1".parse().unwrap();

        for _ in 0..MAX_AUTH_FAILURES {
            assert!(rl.check(&ip));
            rl.record_failure(&ip);
        }
        assert!(!rl.check(&ip));

        rl.record_success(&ip);
        assert!(rl.check(&ip));
    }
}
