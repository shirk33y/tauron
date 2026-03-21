use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
  collections::HashMap,
  fs,
  io::Read,
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
    Arc, RwLock,
  },
  thread,
  time::Duration,
};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tiny_http::{Header, Response, Server, StatusCode};
use uuid::Uuid;

use crate::dev;

use notify::{RecursiveMode, Watcher};

type CmdResult<T = ()> = std::result::Result<T, String>;

const CHROME_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";
const TAURON_ICON: tauri::image::Image<'static> = tauri::include_image!("icons/icon.png");

const BLACK_SPINNER_INIT_SCRIPT: &str = r#"(() => {
  try {
    const style = document.createElement('style');
    style.textContent = `
      html, body { background: #000 !important; }
      #__tauron_boot_overlay { position: fixed; inset: 0; background: #000; display: flex; align-items: center; justify-content: center; z-index: 2147483647; }
      #__tauron_boot_overlay .spinner { width: 28px; height: 28px; border-radius: 9999px; border: 3px solid rgba(160,160,160,0.25); border-top-color: rgba(160,160,160,0.9); animation: __tauron_spin 0.9s linear infinite; }
      @keyframes __tauron_spin { to { transform: rotate(360deg); } }
    `;
    document.documentElement.appendChild(style);
    const overlay = document.createElement('div');
    overlay.id = '__tauron_boot_overlay';
    overlay.innerHTML = `<div class="spinner"></div>`;
    document.documentElement.appendChild(overlay);
    window.addEventListener('DOMContentLoaded', () => {
      const el = document.getElementById('__tauron_boot_overlay');
      if (el) el.remove();
    }, { once: true });

    // Local fullscreen shortcut (window-scoped): Alt+Enter.
    // Avoid OS-global shortcuts so exports and Open mode can coexist.
    const __tauron_invoke = (cmd) => {
      try {
        const t = window.__TAURI__;
        if (!t) return;
        if (t.core && typeof t.core.invoke === 'function') return t.core.invoke(cmd);
        if (typeof t.invoke === 'function') return t.invoke(cmd);
        if (t.tauri && typeof t.tauri.invoke === 'function') return t.tauri.invoke(cmd);
      } catch (_) {}
    };

    window.addEventListener('keydown', (e) => {
      try {
        const key = String(e.key || '').toLowerCase();
        if (e.altKey && (key === 'enter' || e.code === 'Enter')) {
          e.preventDefault();
          e.stopPropagation();
          __tauron_invoke('toggle-fullscreen-window');
        }
      } catch (_) {}
    }, { capture: true });
  } catch (_) {}
})();"#;

#[tauri::command(rename = "toggle-fullscreen-window")]
fn toggle_fullscreen_window(window: tauri::WebviewWindow) -> CmdResult {
  let cur = window.is_fullscreen().unwrap_or(false);
  window.set_fullscreen(!cur).map_err(|e| e.to_string())?;
  Ok(())
}

fn base_domain() -> String {
  std::env::var("TAURON_DOMAIN").unwrap_or_else(|_| "localtest.me".to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppEntry {
  id: Uuid,
  name: String,
  dir: PathBuf,
  #[serde(default)]
  served_dir: Option<PathBuf>,
  #[serde(default)]
  target_url: Option<String>,
  subdomain: String,
}

#[derive(Debug, Clone, Serialize)]
struct AppDto {
  id: String,
  name: String,
  url: String,
  build_state: String,
  build_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ProxyInfo {
  port: u16,
  domain: String,
}

#[derive(Default)]
struct State {
  apps: RwLock<Vec<AppEntry>>,
  proxy_port: AtomicU16,
  build_info: RwLock<HashMap<Uuid, BuildInfo>>,
  versions: RwLock<HashMap<Uuid, Arc<AtomicU64>>>,
  watchers_started: RwLock<HashMap<Uuid, ()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildState {
  Ok,
  Error,
  Building,
}

#[derive(Debug, Clone, Default)]
struct BuildInfo {
  state: BuildState,
  message: Option<String>,
}

impl Default for BuildState {
  fn default() -> Self {
    BuildState::Error
  }
}

fn project_dirs() -> Result<ProjectDirs> {
  ProjectDirs::from("me", "tauron", "tauron").context("could not determine config directory")
}

fn config_path() -> Result<PathBuf> {
  let dirs = project_dirs()?;
  Ok(dirs.config_dir().join("apps.json"))
}

fn load_apps() -> Result<Vec<AppEntry>> {
  let path = config_path()?;
  if !path.exists() {
    return Ok(Vec::new());
  }
  let content = fs::read_to_string(path)?;
  Ok(serde_json::from_str(&content)?)
}

fn save_apps(apps: &[AppEntry]) -> Result<()> {
  let path = config_path()?;
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)?;
  }
  fs::write(path, serde_json::to_string_pretty(apps)?)?;
  Ok(())
}

fn normalize_url(input: &str) -> String {
  let s = input.trim();
  if s.starts_with("http://") || s.starts_with("https://") {
    return s.to_string();
  }
  format!("https://{s}")
}

fn url_to_name(url: &str) -> String {
  let mut s = url.trim();
  if let Some(rest) = s.strip_prefix("http://") {
    s = rest;
  }
  if let Some(rest) = s.strip_prefix("https://") {
    s = rest;
  }
  s.split('/').next().unwrap_or("URL").to_string()
}

#[tauri::command]
fn add_url(state: tauri::State<'_, Arc<State>>, url: String) -> CmdResult {
  let target_url = normalize_url(&url);
  let name = url_to_name(&target_url);

  let mut apps = state.apps.write().unwrap();
  let base = sanitize_subdomain(&name);
  let subdomain = unique_subdomain(&apps, &base);

  let id = Uuid::new_v4();
  apps.push(AppEntry {
    id,
    name,
    dir: PathBuf::new(),
    served_dir: None,
    target_url: Some(target_url),
    subdomain,
  });

  save_apps(&apps).map_err(|e| e.to_string())?;
  state.build_info.write().unwrap().insert(
    id,
    BuildInfo {
      state: BuildState::Ok,
      message: Some("Build: NONE".to_string()),
    },
  );

  ensure_app_runtime_state(state.inner(), id);
  Ok(())
}

fn sanitize_subdomain(s: &str) -> String {
  let mut out = String::new();
  for ch in s.chars() {
    let ok = ch.is_ascii_alphanumeric() || ch == '-';
    if ok {
      out.push(ch.to_ascii_lowercase());
    } else if ch.is_whitespace() || ch == '_' {
      out.push('-');
    }
  }
  let out = out.trim_matches('-').to_string();
  if out.is_empty() {
    "app".to_string()
  } else {
    out
  }
}

fn unique_subdomain(existing: &[AppEntry], base: &str) -> String {
  if existing.iter().all(|a| a.subdomain != base) {
    return base.to_string();
  }
  for i in 2..10000 {
    let cand = format!("{base}{i}");
    if existing.iter().all(|a| a.subdomain != cand) {
      return cand;
    }
  }
  format!("{base}-{}", Uuid::new_v4().simple())
}

fn url_for(app: &AppEntry, port: u16) -> String {
  let domain = base_domain();
  if port == 80 {
    format!("http://{}.{}", app.subdomain, domain)
  } else {
    format!("http://{}.{}:{}", app.subdomain, domain, port)
  }
}

fn served_dir_for(app: &AppEntry) -> PathBuf {
  if app.target_url.is_some() {
    return PathBuf::new();
  }
  if let Some(d) = &app.served_dir {
    return d.clone();
  }

  // If the app was built into `.tauron/dev` (static mode does not generate bundle.js),
  // prefer serving from that output directory.
  if app.dir.join(".tauron").join("dev").join("index.html").exists() {
    return app.dir.join(".tauron").join("dev");
  }

  if app.dir.join("bundle.js").exists() {
    return app.dir.clone();
  }
  if app.dir.join(".tauron").join("dev").join("bundle.js").exists() {
    return app.dir.join(".tauron").join("dev");
  }

  app.dir.clone()
}

fn project_dir_for_build(app: &AppEntry) -> PathBuf {
  if app.target_url.is_some() {
    return PathBuf::new();
  }
  if app.dir.join("index.html").exists() {
    return app.dir.clone();
  }

  let d = if let Some(sd) = &app.served_dir { sd } else { &app.dir };
  if d.file_name().and_then(|s| s.to_str()) == Some("dev")
    && d.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) == Some(".tauron")
  {
    if let Some(root) = d.parent().and_then(|p| p.parent()) {
      return root.to_path_buf();
    }
  }

  app.dir.clone()
}

fn start_proxy(state: Arc<State>) -> Result<()> {
  let domain = base_domain();
  let suffix = format!(".{domain}");

  let mut chosen: Option<(u16, Server)> = None;
  for port in std::iter::once(80u16).chain(3180u16..3200u16) {
    match Server::http(format!("127.0.0.1:{port}")) {
      Ok(server) => {
        chosen = Some((port, server));
        break;
      }
      Err(_) => continue,
    }
  }

  let (port, server) = chosen.context("failed to find a free port for proxy")?;
  state.proxy_port.store(port, Ordering::SeqCst);

  thread::spawn(move || {
    for request in server.incoming_requests() {
      let host = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Host"))
        .map(|h| h.value.as_str())
        .unwrap_or_default();

      let subdomain = host
        .split(':')
        .next()
        .unwrap_or("")
        .strip_suffix(suffix.as_str())
        .unwrap_or("");

      let app = {
        let apps = state.apps.read().unwrap();
        apps.iter().find(|a| a.subdomain == subdomain).cloned()
      };
      let Some(app) = app else {
        let _ = request.respond(Response::from_string("Unknown app").with_status_code(404));
        continue;
      };

      if request.url() == "/__tauron_version" {
        let v = {
          let versions = state.versions.read().unwrap();
          versions
            .get(&app.id)
            .map(|a| a.load(Ordering::SeqCst))
            .unwrap_or(1)
            .to_string()
        };
        let header = Header::from_bytes(&b"Content-Type"[..], &b"text/plain"[..]);
        if let Ok(header) = header {
          let resp = Response::from_string(v)
            .with_status_code(StatusCode(200))
            .with_header(header);
          let _ = request.respond(resp);
        } else {
          let _ = request.respond(Response::from_string("Header error").with_status_code(500));
        }
        continue;
      }

      if let Some(target) = &app.target_url {
        let location = Header::from_bytes(&b"Location"[..], target.as_bytes());
        if let Ok(location) = location {
          let resp = Response::from_string("")
            .with_status_code(StatusCode(302))
            .with_header(location);
          let _ = request.respond(resp);
        } else {
          let _ = request.respond(Response::from_string("Header error").with_status_code(500));
        }
        continue;
      }

      let base_dir = served_dir_for(&app);
      let is_dev_out_dir = base_dir
        .file_name()
        .and_then(|s| s.to_str())
        == Some("dev")
        && base_dir
          .parent()
          .and_then(|p| p.file_name())
          .and_then(|s| s.to_str())
          == Some(".tauron");
      let is_static_out_dir = base_dir.join(".tauron_static").exists();
      let has_bundle_js = base_dir.join("bundle.js").exists();
      // Only inject hot-reload for Tauron-bundled apps (bundle.js exists), never for static sites.
      let inject_reload = is_dev_out_dir && !is_static_out_dir && has_bundle_js;

      let mut rel = request.url().trim_start_matches('/');
      if rel.is_empty() {
        rel = "index.html";
      }

      if rel.contains("..") {
        let _ = request.respond(Response::from_string("Bad path").with_status_code(400));
        continue;
      }

      let path = base_dir.join(rel);
      if !path.exists() || path.is_dir() {
        let _ = request.respond(Response::from_string("Not found").with_status_code(404));
        continue;
      }

      let mut f = match fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => {
          let _ = request.respond(Response::from_string("Not found").with_status_code(404));
          continue;
        }
      };

      let mut buf = Vec::new();
      if f.read_to_end(&mut buf).is_err() {
        let _ = request.respond(Response::from_string("Read error").with_status_code(500));
        continue;
      }

      let content_type = if rel.ends_with(".html") {
        "text/html"
      } else if rel.ends_with(".js") {
        "application/javascript"
      } else if rel.ends_with(".css") {
        "text/css"
      } else if rel.ends_with(".json") {
        "application/json"
      } else if rel.ends_with(".png") {
        "image/png"
      } else if rel.ends_with(".jpg") || rel.ends_with(".jpeg") {
        "image/jpeg"
      } else if rel.ends_with(".svg") {
        "image/svg+xml"
      } else {
        "application/octet-stream"
      };

      let header = match Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        Ok(h) => h,
        Err(_) => {
          let _ = request.respond(Response::from_string("Header error").with_status_code(500));
          continue;
        }
      };

      let mut out_buf = buf;
      if inject_reload && rel.ends_with(".html") {
        if let Ok(s) = String::from_utf8(out_buf.clone()) {
          let inject = "<script>\n(() => {\n  let last = null;\n  async function poll() {\n    try {\n      const r = await fetch('/__tauron_version', { cache: 'no-store' });\n      const v = await r.text();\n      if (last === null) last = v;\n      else if (v !== last) location.reload();\n    } catch (_) {}\n    setTimeout(poll, 300);\n  }\n  poll();\n})();\n</script>\n";
          let injected = if s.contains("</body>") {
            s.replacen("</body>", &format!("{inject}</body>"), 1)
          } else {
            format!("{s}\n{inject}")
          };
          out_buf = injected.into_bytes();
        }
      }

      let resp = Response::from_data(out_buf)
        .with_status_code(StatusCode(200))
        .with_header(header);
      let _ = request.respond(resp);
    }
  });

  Ok(())
}

#[tauri::command]
fn list_apps(state: tauri::State<'_, Arc<State>>) -> Vec<AppDto> {
  let port = state.proxy_port.load(Ordering::SeqCst);
  let apps = state.apps.read().unwrap();
  let build_info = state.build_info.read().unwrap();
  apps
    .iter()
    .map(|a| AppDto {
      id: a.id.to_string(),
      name: a.name.clone(),
      url: a
        .target_url
        .clone()
        .unwrap_or_else(|| url_for(a, port)),
      build_state: build_info
        .get(&a.id)
        .map(|i| match i.state {
          BuildState::Ok => "ok",
          BuildState::Error => "error",
          BuildState::Building => "building",
        })
        .unwrap_or_else(|| {
          if a.target_url.is_some() {
            return "ok";
          }
          let served = served_dir_for(a);
          if served.join("bundle.js").exists() {
            "ok"
          } else {
            "ok"
          }
        })
        .to_string(),
      build_message: build_info
        .get(&a.id)
        .map(|i| i.message.clone())
        .unwrap_or_else(|| {
          if a.target_url.is_some() {
            return Some("Build: NONE".to_string());
          }
          let served = served_dir_for(a);
          if served.join("bundle.js").exists() {
            None
          } else {
            Some("Build: NONE".to_string())
          }
        }),
    })
    .collect()
}

fn should_ignore_watch_event(project_dir: &Path, p: &Path) -> bool {
  let rel = match p.strip_prefix(project_dir) {
    Ok(r) => r,
    Err(_) => return false,
  };

  let mut it = rel.components();
  let first = match it.next() {
    Some(c) => c,
    None => return false,
  };
  let first = first.as_os_str().to_string_lossy();
  matches!(first.as_ref(), ".tauron" | "target" | ".git" | "node_modules" | "dist")
}

fn ensure_app_runtime_state(state: &Arc<State>, id: Uuid) {
  {
    let mut versions = state.versions.write().unwrap();
    versions.entry(id).or_insert_with(|| Arc::new(AtomicU64::new(1)));
  }
}

fn bump_version(state: &Arc<State>, id: Uuid) {
  if let Some(v) = state.versions.read().unwrap().get(&id) {
    v.fetch_add(1, Ordering::SeqCst);
  }
}

fn spawn_watcher_for_app(state: Arc<State>, id: Uuid) {
  {
    let mut started = state.watchers_started.write().unwrap();
    if started.contains_key(&id) {
      return;
    }
    started.insert(id, ());
  }

  let (project_dir, is_url) = {
    let apps = state.apps.read().unwrap();
    let Some(app) = apps.iter().find(|a| a.id == id) else {
      return;
    };
    (app.dir.clone(), app.target_url.is_some())
  };

  if is_url || project_dir.as_os_str().is_empty() {
    return;
  }

  thread::spawn(move || {
    let watch_root_for_callback = project_dir.clone();
    let watch_root_for_watch = watch_root_for_callback.clone();

    let mut watcher = notify::recommended_watcher(move |res: std::result::Result<notify::Event, notify::Error>| {
      let Ok(ev) = res else {
        return;
      };

      if ev
        .paths
        .iter()
        .all(|p| should_ignore_watch_event(&watch_root_for_callback, p))
      {
        return;
      }

      thread::sleep(Duration::from_millis(50));

      state.build_info.write().unwrap().insert(
        id,
        BuildInfo {
          state: BuildState::Building,
          message: Some("Building…".to_string()),
        },
      );

      match dev::build(&watch_root_for_callback) {
        Ok(out_dir) => {
          {
            let mut apps = state.apps.write().unwrap();
            if let Some(app) = apps.iter_mut().find(|a| a.id == id) {
              app.served_dir = Some(out_dir);
            }
            let _ = save_apps(&apps);
          }
          state.build_info.write().unwrap().insert(
            id,
            BuildInfo {
              state: BuildState::Ok,
              message: None,
            },
          );
          bump_version(&state, id);
        }
        Err(e) => {
          state.build_info.write().unwrap().insert(
            id,
            BuildInfo {
              state: BuildState::Error,
              message: Some(format!("{:#}", e)),
            },
          );
        }
      }
    })
    .expect("watcher init failed");

    watcher
      .watch(watch_root_for_watch.as_path(), RecursiveMode::Recursive)
      .expect("watch failed");

    loop {
      thread::sleep(Duration::from_secs(3600));
    }
  });
}

#[tauri::command]
fn get_proxy_info(state: tauri::State<'_, Arc<State>>) -> ProxyInfo {
  ProxyInfo {
    port: state.proxy_port.load(Ordering::SeqCst),
    domain: base_domain(),
  }
}

fn ensure_has_index(dir: &Path) -> Result<()> {
  let index = dir.join("index.html");
  anyhow::ensure!(index.exists(), "selected directory must contain index.html");
  Ok(())
}

#[tauri::command]
fn add_app(state: tauri::State<'_, Arc<State>>, dir: String) -> CmdResult {
  let dir = PathBuf::from(dir);
  ensure_has_index(&dir).map_err(|e| e.to_string())?;

  let id = Uuid::new_v4();
  let name = dir
    .file_name()
    .and_then(|s| s.to_str())
    .unwrap_or("App")
    .to_string();

  // Add even if build fails (so the user can see error status + retry build).
  {
    let mut apps = state.apps.write().unwrap();
    let base = sanitize_subdomain(&name);
    let subdomain = unique_subdomain(&apps, &base);

    apps.push(AppEntry {
      id,
      name: name.clone(),
      dir: dir.clone(),
      served_dir: None,
      target_url: None,
      subdomain,
    });

    save_apps(&apps).map_err(|e| e.to_string())?;
  }

  ensure_app_runtime_state(state.inner(), id);
  spawn_watcher_for_app(state.inner().clone(), id);

  state.build_info.write().unwrap().insert(
    id,
    BuildInfo {
      state: BuildState::Building,
      message: Some("Building…".to_string()),
    },
  );

  match dev::build(&dir) {
    Ok(out_dir) => {
      {
        let mut apps = state.apps.write().unwrap();
        if let Some(app) = apps.iter_mut().find(|a| a.id == id) {
          app.served_dir = Some(out_dir);
        }
        save_apps(&apps).map_err(|e| e.to_string())?;
      }
      state.build_info.write().unwrap().insert(
        id,
        BuildInfo {
          state: BuildState::Ok,
          message: None,
        },
      );
    }
    Err(e) => {
      let msg = format!("{:#}", e);
      state.build_info.write().unwrap().insert(
        id,
        BuildInfo {
          state: BuildState::Error,
          message: Some(msg),
        },
      );
    }
  }

  Ok(())
}

#[tauri::command]
fn edit_app(state: tauri::State<'_, Arc<State>>, id: String, name: String) -> CmdResult {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
  let mut apps = state.apps.write().unwrap();
  let Some(app) = apps.iter_mut().find(|a| a.id == id) else {
    return Err("app not found".to_string());
  };
  app.name = name;
  save_apps(&apps).map_err(|e| e.to_string())?;
  Ok(())
}

#[tauri::command]
fn delete_app(state: tauri::State<'_, Arc<State>>, id: String) -> CmdResult {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
  let mut apps = state.apps.write().unwrap();
  apps.retain(|a| a.id != id);
  state.build_info.write().unwrap().remove(&id);
  save_apps(&apps).map_err(|e| e.to_string())?;
  Ok(())
}

#[tauri::command]
fn open_in_browser(state: tauri::State<'_, Arc<State>>, id: String) -> CmdResult {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
  let port = state.proxy_port.load(Ordering::SeqCst);
  let apps = state.apps.read().unwrap();
  let Some(app) = apps.iter().find(|a| a.id == id) else {
    return Err("app not found".to_string());
  };
  let url = app
    .target_url
    .clone()
    .unwrap_or_else(|| url_for(app, port));
  thread::spawn(move || {
    let _ = open::that(url);
  });
  Ok(())
}

#[tauri::command]
async fn open_app_window(app: tauri::AppHandle, state: tauri::State<'_, Arc<State>>, id: String) -> CmdResult {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
  let port = state.proxy_port.load(Ordering::SeqCst);
  let app_entry = {
    let apps = state.apps.read().unwrap();
    apps
      .iter()
      .find(|a| a.id == id)
      .cloned()
      .ok_or_else(|| "app not found".to_string())?
  };

  let label = format!("app-{}", app_entry.id);
  if let Some(w) = app.get_webview_window(&label) {
    let _ = w.set_focus();
    return Ok(());
  }

  let url_str = app_entry
    .target_url
    .clone()
    .unwrap_or_else(|| url_for(&app_entry, port));
  let url = tauri::Url::parse(&url_str).map_err(|e| e.to_string())?;

  let title = app_entry.name.clone();
  let w = WebviewWindowBuilder::new(&app, label, WebviewUrl::External(url))
    .title(title)
    .background_color(tauri::webview::Color(0, 0, 0, 255))
    .initialization_script(BLACK_SPINNER_INIT_SCRIPT)
    .icon(TAURON_ICON)
    .map_err(|e| e.to_string())?
    .user_agent(CHROME_USER_AGENT)
    .build()
    .map_err(|e| e.to_string())?;
  let _ = w.set_focus();
  Ok(())
}

#[tauri::command]
fn build_app(state: tauri::State<'_, Arc<State>>, id: String) -> CmdResult<String> {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;

  ensure_app_runtime_state(state.inner(), id);

  {
    let mut info = state.build_info.write().unwrap();
    info.insert(
      id,
      BuildInfo {
        state: BuildState::Building,
        message: Some("Building…".to_string()),
      },
    );
  }

  let state = state.inner().clone();
  thread::spawn(move || {
    let project_dir = {
      let apps = state.apps.read().unwrap();
      let Some(app) = apps.iter().find(|a| a.id == id) else {
        state.build_info.write().unwrap().insert(
          id,
          BuildInfo {
            state: BuildState::Error,
            message: Some("app not found".to_string()),
          },
        );
        return;
      };
      if app.target_url.is_some() {
        state.build_info.write().unwrap().insert(
          id,
          BuildInfo {
            state: BuildState::Ok,
            message: Some("Build: NONE".to_string()),
          },
        );
        return;
      }
      project_dir_for_build(app)
    };

    match dev::build(&project_dir) {
      Ok(out_dir) => {
        {
          let mut apps = state.apps.write().unwrap();
          if let Some(app) = apps.iter_mut().find(|a| a.id == id) {
            app.served_dir = Some(out_dir);
          }
          let _ = save_apps(&apps);
        }
        state.build_info.write().unwrap().insert(
          id,
          BuildInfo {
            state: BuildState::Ok,
            message: None,
          },
        );
        bump_version(&state, id);
      }
      Err(e) => {
        state.build_info.write().unwrap().insert(
          id,
          BuildInfo {
            state: BuildState::Error,
            message: Some(format!("{:#}", e)),
          },
        );
      }
    }
  });

  Ok("Building…".to_string())
}

#[tauri::command]
async fn export_app(
  state: tauri::State<'_, Arc<State>>,
  id: String,
  out: String,
  name: Option<String>,
  fullscreen: Option<bool>,
) -> CmdResult<String> {
  let id = Uuid::parse_str(&id).map_err(|e| e.to_string())?;

  let project_dir = {
    let apps = state.apps.read().unwrap();
    let Some(app) = apps.iter().find(|a| a.id == id) else {
      return Err("app not found".to_string());
    };
    if app.target_url.is_some() {
      return Err("cannot export URL apps".to_string());
    }
    project_dir_for_build(app)
  };

  let out_path = std::path::PathBuf::from(out);
  let app_name = name.unwrap_or_else(|| {
    project_dir
      .file_name()
      .and_then(|s| s.to_str())
      .unwrap_or("Tauron App")
      .to_string()
  });
  let fullscreen = fullscreen.unwrap_or(false);

  let exported = tokio::task::spawn_blocking(move || {
    crate::packaged::export_packaged(&project_dir, "prod", &out_path, &app_name, fullscreen)
  })
  .await
  .map_err(|e| e.to_string())?
  .map_err(|e| e.to_string())?;

  Ok(exported.to_string_lossy().to_string())
}

#[derive(serde::Serialize)]
struct ExportNameSuggestion {
  exists: bool,
  next_name: String,
}

#[tauri::command]
fn export_suggest_name(dir: String, base_name: String) -> CmdResult<ExportNameSuggestion> {
  use std::path::Path;
  let dir = std::path::PathBuf::from(dir);

  if base_name.trim().is_empty() {
    return Err("base_name is empty".to_string());
  }

  let base_exe = base_name.trim();
  let base_path = dir.join(base_exe);
  let exists = base_path.exists();

  if !exists {
    return Ok(ExportNameSuggestion {
      exists: false,
      next_name: base_exe.to_string(),
    });
  }

  let stem = Path::new(base_exe)
    .file_stem()
    .and_then(|s| s.to_str())
    .unwrap_or(base_exe);
  let ext = Path::new(base_exe)
    .extension()
    .and_then(|s| s.to_str())
    .unwrap_or("exe");

  let mut max_n: u32 = 0;
  if let Ok(rd) = std::fs::read_dir(&dir) {
    for ent in rd.flatten() {
      let p = ent.path();
      if !p.is_file() {
        continue;
      }
      let Some(file) = p.file_name().and_then(|s| s.to_str()) else {
        continue;
      };
      // Match: <stem>-<n>.<ext>
      if !file.to_ascii_lowercase().ends_with(&format!(".{}", ext.to_ascii_lowercase())) {
        continue;
      }
      let file_stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
      let Some(rest) = file_stem.strip_prefix(&format!("{}-", stem)) else {
        continue;
      };
      if let Ok(n) = rest.parse::<u32>() {
        max_n = max_n.max(n);
      }
    }
  }

  let next_n = max_n.saturating_add(1);
  Ok(ExportNameSuggestion {
    exists: true,
    next_name: format!("{}-{}.{}", stem, next_n, ext),
  })
}

#[tauri::command]
fn open_location(path: String) -> CmdResult {
  let p = std::path::PathBuf::from(path);
  let dir = p.parent().unwrap_or_else(|| std::path::Path::new("."));
  open::that(dir).map_err(|e| e.to_string())?;
  Ok(())
}

#[tauri::command]
fn get_platform() -> CmdResult<String> {
  Ok(std::env::consts::OS.to_string())
}

#[tauri::command]
fn get_build_stamp() -> CmdResult<String> {
  Ok(option_env!("TAURON_BUILD_STAMP")
    .unwrap_or("unknown")
    .to_string())
}

#[tauri::command]
fn get_desktop_dir() -> CmdResult<String> {
  // Best-effort: on Windows this should resolve to the user's Desktop.
  // On other platforms, fall back to the home directory.
  let p = directories::UserDirs::new()
    .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
    .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()))
    .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
    .or_else(|| std::env::current_dir().ok())
    .unwrap_or_else(|| std::path::PathBuf::from("."));

  Ok(p.to_string_lossy().to_string())
}

pub fn run() -> Result<()> {
  let is_wsl = std::env::var_os("WSL_INTEROP").is_some()
    || std::env::var_os("WSL_DISTRO_NAME").is_some()
    || std::fs::read_to_string("/proc/sys/kernel/osrelease")
      .map(|s| s.to_ascii_lowercase().contains("microsoft"))
      .unwrap_or(false);

  if is_wsl {
    std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
    std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    if std::env::var_os("GDK_BACKEND").is_none() {
      std::env::set_var("GDK_BACKEND", "x11");
    }
  }

  let state = Arc::new(State::default());

  // Devtools state for our shortcut toggle.
  // Note: this is best-effort. If the user closes devtools via UI, our state may desync,
  // but pressing the shortcut will re-toggle.
  let devtools_open = Arc::new(AtomicBool::new(false));

  let apps = load_apps().unwrap_or_default();
  {
    let mut guard = state.apps.write().unwrap();
    *guard = apps;
  }

  {
    let apps = state.apps.read().unwrap();
    for a in apps.iter() {
      ensure_app_runtime_state(&state, a.id);
      spawn_watcher_for_app(state.clone(), a.id);
    }
  }

  {
    let apps = state.apps.read().unwrap();
    let mut info = state.build_info.write().unwrap();
    for a in apps.iter() {
      let served = served_dir_for(a);
      if served.join("bundle.js").exists() {
        info.insert(
          a.id,
          BuildInfo {
            state: BuildState::Ok,
            message: None,
          },
        );
      } else {
        info.insert(
          a.id,
          BuildInfo {
            state: BuildState::Ok,
            message: Some("Build: NONE".to_string()),
          },
        );
      }
    }
  }

  start_proxy(state.clone())?;

  tauri::Builder::default()
    .manage(state)
    .plugin(tauri_plugin_dialog::init())
    .setup(move |app| {
      #[cfg(desktop)]
      {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut, ShortcutState};

        #[cfg(debug_assertions)]
        let toggle_shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::KeyI);
        #[cfg(debug_assertions)]
        let devtools_open = devtools_open.clone();

        app.handle().plugin(
          tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |_app, shortcut, event| {
              #[cfg(debug_assertions)]
              {
                if shortcut == &toggle_shortcut {
                  if matches!(event.state(), ShortcutState::Pressed) {
                    let should_close = devtools_open.load(Ordering::SeqCst);
                    if let Some(w) = _app.get_webview_window("manager") {
                      if should_close {
                        w.close_devtools();
                      } else {
                        w.open_devtools();
                      }
                    }
                    devtools_open.store(!should_close, Ordering::SeqCst);
                  }
                }
              }
            })
            .build(),
        )?;

        #[cfg(debug_assertions)]
        {
          // Register as a global shortcut so it still triggers when the DevTools window has focus.
          // Avoid panic/crash if the shortcut is already registered (e.g. previous instance didn't clean up).
          if app.global_shortcut().is_registered(toggle_shortcut.clone()) {
            let _ = app.global_shortcut().unregister(toggle_shortcut.clone());
          }
          let _ = app.global_shortcut().register(toggle_shortcut);
        }
      }

      Ok(())
    })
    .invoke_handler(tauri::generate_handler![
      list_apps,
      get_proxy_info,
      get_platform,
      get_build_stamp,
      get_desktop_dir,
      toggle_fullscreen_window,
      export_suggest_name,
      add_app,
      add_url,
      edit_app,
      delete_app,
      open_in_browser,
      open_app_window,
      build_app,
      export_app,
      open_location,
    ])
    .run(tauri::generate_context!())
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

  Ok(())
}
