use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tauri::Manager;
use std::{
  fs,
  io::{Read, Seek, SeekFrom, Write},
  net::TcpListener,
  path::{Path, PathBuf},
  thread,
};
use tiny_http::{Header, Response, Server, StatusCode};
use walkdir::WalkDir;
use std::sync::Arc;

mod runtime_stub {
  include!(concat!(env!("OUT_DIR"), "/runtime_stub.rs"));
}

const TRAILER_MAGIC: &[u8; 8] = b"TAUPKG01";
const TRAILER_LEN: u64 = 8 + 8 + 8;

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
    overlay.innerHTML = `<div class=\"spinner\"></div>`;
    document.documentElement.appendChild(overlay);
    window.addEventListener('DOMContentLoaded', () => {
      const el = document.getElementById('__tauron_boot_overlay');
      if (el) el.remove();
    }, { once: true });

    // Local fullscreen toggle for the focused webview.
    // Avoid OS-global shortcuts so Tauron/Open mode and exported EXEs don't fight each other.
    window.addEventListener('keydown', (e) => {
      try {
        const key = String(e.key || '').toLowerCase();
        if (e.altKey && (key === 'enter' || e.code === 'Enter')) {
          e.preventDefault();
          e.stopPropagation();
          const core = window.__TAURI__ && window.__TAURI__.core;
          if (core && typeof core.invoke === 'function') {
            core.invoke('toggle_fullscreen');
          }
        }
      } catch (_) {}
    }, { capture: true });
  } catch (_) {}
})();"#;

#[tauri::command]
fn toggle_fullscreen(app: tauri::AppHandle) -> std::result::Result<(), String> {
  if let Some(w) = app.get_webview_window("app") {
    let cur = w.is_fullscreen().unwrap_or(false);
    w.set_fullscreen(!cur).map_err(|e| e.to_string())?;
  }
  Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageManifest {
  pub name: String,
  pub start_path: String,
  #[serde(default)]
  pub fullscreen: bool,
}

pub fn run_packaged_runtime_only() -> Result<()> {
  let exe_path = std::env::current_exe()?;
  let mut exe = fs::File::open(&exe_path)?;
  let trailer = read_trailer(&mut exe)?;

  let (_exe_path, mut exe, zip_len, manifest_len) = if let Some((zip_len, manifest_len)) = trailer {
    (exe_path, exe, zip_len, manifest_len)
  } else {
    // Same caveat as has_packaged_payload(): in some environments current_exe may point to a host.
    let Some(arg0) = std::env::args_os().next() else {
      anyhow::bail!("no packaged payload");
    };
    let arg0_path = PathBuf::from(arg0);
    let mut exe2 = fs::File::open(&arg0_path)
      .with_context(|| format!("failed to open executable: {}", arg0_path.display()))?;
    let Some((zip_len, manifest_len)) = read_trailer(&mut exe2)? else {
      anyhow::bail!("no packaged payload");
    };
    (arg0_path, exe2, zip_len, manifest_len)
  };

  let exe_len = exe.metadata()?.len();
  let trailer_off = exe_len - TRAILER_LEN;
  let manifest_off = trailer_off - manifest_len;
  let zip_off = manifest_off - zip_len;

  exe.seek(SeekFrom::Start(zip_off))?;
  let mut zip_bytes = vec![0u8; zip_len as usize];
  exe.read_exact(&mut zip_bytes)?;

  exe.seek(SeekFrom::Start(manifest_off))?;
  let mut manifest_bytes = vec![0u8; manifest_len as usize];
  exe.read_exact(&mut manifest_bytes)?;

  let manifest: PackageManifest = serde_json::from_slice(&manifest_bytes)
    .context("failed to parse package manifest")?;

  let listener = TcpListener::bind("127.0.0.1:0")?;
  let port = listener.local_addr()?.port();
  drop(listener);

  let zip_bytes = Arc::new(zip_bytes);
  thread::spawn(move || {
    let zip_bytes = zip_bytes;
    let archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes.as_slice()));
    let Ok(mut archive) = archive else {
      return;
    };
    let server = match Server::http(format!("127.0.0.1:{port}")) {
      Ok(s) => s,
      Err(_) => return,
    };

    for request in server.incoming_requests() {
      let mut rel = request.url().trim_start_matches('/');
      if rel.is_empty() {
        rel = "index.html";
      }
      if rel.contains("..") {
        let _ = request.respond(Response::from_string("Bad path").with_status_code(400));
        continue;
      }
      let mut buf = Vec::new();
      let mut file = match archive.by_name(rel) {
        Ok(f) => f,
        Err(_) => {
          let _ = request.respond(Response::from_string("Not found").with_status_code(404));
          continue;
        }
      };
      if std::io::Read::read_to_end(&mut file, &mut buf).is_err() {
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
      } else if rel.ends_with(".ico") {
        "image/x-icon"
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

      let resp = Response::from_data(buf)
        .with_status_code(StatusCode(200))
        .with_header(header);
      let _ = request.respond(resp);
    }
  });

  let start = manifest.start_path.trim_start_matches('/');
  let url = format!("http://127.0.0.1:{port}/{}", start);

  let mut context = tauri::generate_context!();
  // IMPORTANT: don't auto-create the manager window from tauri.conf.json.
  // This avoids the 2-window issue for packaged exports.
  context.config_mut().app.windows.clear();

  tauri::Builder::default()
    .setup(move |app| {
      let w = tauri::WebviewWindowBuilder::new(app, "app", tauri::WebviewUrl::External(url.parse()?))
        .title(manifest.name.clone())
        .background_color(tauri::webview::Color(0, 0, 0, 255))
        .initialization_script(BLACK_SPINNER_INIT_SCRIPT)
        .visible(false)
        .build()?;
      if manifest.fullscreen {
        let _ = w.set_fullscreen(true);
        let _ = w.maximize();
      }
      let _ = w.show();
      let _ = w.set_focus();
      Ok(())
    })
    .invoke_handler(tauri::generate_handler![toggle_fullscreen])
    .run(context)
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

  Ok(())
}

fn normalize_rel_path(p: &Path) -> Option<String> {
  let mut out = Vec::new();
  for comp in p.components() {
    match comp {
      std::path::Component::Normal(s) => out.push(s.to_string_lossy().to_string()),
      std::path::Component::CurDir => {}
      _ => return None,
    }
  }
  Some(out.join("/"))
}

fn zip_dir(src_dir: &Path) -> Result<Vec<u8>> {
  let mut buf = std::io::Cursor::new(Vec::new());
  let mut zip = zip::ZipWriter::new(&mut buf);
  let options = zip::write::FileOptions::<()>::default()
    .compression_method(zip::CompressionMethod::Stored)
    .unix_permissions(0o644);

  for ent in WalkDir::new(src_dir) {
    let ent = ent?;
    let p = ent.path();
    let rel = p.strip_prefix(src_dir).unwrap_or(p);
    let rel = normalize_rel_path(rel).context("invalid path in dist")?;
    if rel.is_empty() {
      continue;
    }

    if ent.file_type().is_dir() {
      zip.add_directory(rel, options)?;
      continue;
    }

    zip.start_file(rel, options)?;
    let data = fs::read(p)?;
    zip.write_all(&data)?;
  }

  zip.finish()?;
  Ok(buf.into_inner())
}

fn extract_zip(zip_bytes: &[u8], out_dir: &Path) -> Result<()> {
  fs::create_dir_all(out_dir)?;
  let rdr = std::io::Cursor::new(zip_bytes);
  let mut archive = zip::ZipArchive::new(rdr)?;

  for i in 0..archive.len() {
    let mut file = archive.by_index(i)?;
    let Some(name) = file.enclosed_name().map(|p| p.to_path_buf()) else {
      continue;
    };
    let out_path = out_dir.join(name);

    if file.is_dir() {
      fs::create_dir_all(&out_path)?;
      continue;
    }

    if let Some(parent) = out_path.parent() {
      fs::create_dir_all(parent)?;
    }
    let mut out = fs::File::create(&out_path)?;
    std::io::copy(&mut file, &mut out)?;
  }

  Ok(())
}

fn read_trailer(exe: &mut fs::File) -> Result<Option<(u64, u64)>> {
  let len = exe.metadata()?.len();
  if len < TRAILER_LEN {
    return Ok(None);
  }

  exe.seek(SeekFrom::End(-(TRAILER_LEN as i64)))?;
  let mut magic = [0u8; 8];
  exe.read_exact(&mut magic)?;
  if &magic != TRAILER_MAGIC {
    return Ok(None);
  }

  let mut a = [0u8; 8];
  let mut b = [0u8; 8];
  exe.read_exact(&mut a)?;
  exe.read_exact(&mut b)?;

  let zip_len = u64::from_le_bytes(a);
  let manifest_len = u64::from_le_bytes(b);

  if zip_len + manifest_len + TRAILER_LEN > len {
    anyhow::bail!("invalid package trailer lengths");
  }

  Ok(Some((zip_len, manifest_len)))
}

fn has_packaged_payload_for_path(p: &Path) -> Result<bool> {
  let mut exe = fs::File::open(p)
    .with_context(|| format!("failed to open executable for payload detection: {}", p.display()))?;
  Ok(read_trailer(&mut exe)?.is_some())
}

pub fn has_packaged_payload() -> Result<bool> {
  let exe_path = std::env::current_exe()?;
  if has_packaged_payload_for_path(&exe_path)? {
    return Ok(true);
  }

  // Some environments (notably Wine) may report the host binary via current_exe().
  // Fall back to argv[0] if it looks like an executable path.
  if let Some(arg0) = std::env::args_os().next() {
    let arg0_path = PathBuf::from(arg0);
    if arg0_path != exe_path {
      if arg0_path.exists() {
        if has_packaged_payload_for_path(&arg0_path)? {
          return Ok(true);
        }
      }
    }
  }

  Ok(false)
}

pub fn run_packaged() -> Result<()> {
  let exe_path = std::env::current_exe()?;
  let mut exe = fs::File::open(&exe_path)?;
  let trailer = read_trailer(&mut exe)?;

  let (exe_path, mut exe, zip_len, manifest_len) = if let Some((zip_len, manifest_len)) = trailer {
    (exe_path, exe, zip_len, manifest_len)
  } else {
    // Same caveat as has_packaged_payload(): in some environments current_exe may point to a host.
    let Some(arg0) = std::env::args_os().next() else {
      anyhow::bail!("no packaged payload");
    };
    let arg0_path = PathBuf::from(arg0);
    let mut exe2 = fs::File::open(&arg0_path)
      .with_context(|| format!("failed to open executable: {}", arg0_path.display()))?;
    let Some((zip_len, manifest_len)) = read_trailer(&mut exe2)? else {
      anyhow::bail!("no packaged payload");
    };
    (arg0_path, exe2, zip_len, manifest_len)
  };

  let exe_len = exe.metadata()?.len();
  let trailer_off = exe_len - TRAILER_LEN;
  let manifest_off = trailer_off - manifest_len;
  let zip_off = manifest_off - zip_len;

  exe.seek(SeekFrom::Start(zip_off))?;
  let mut zip_bytes = vec![0u8; zip_len as usize];
  exe.read_exact(&mut zip_bytes)?;

  exe.seek(SeekFrom::Start(manifest_off))?;
  let mut manifest_bytes = vec![0u8; manifest_len as usize];
  exe.read_exact(&mut manifest_bytes)?;

  let manifest: PackageManifest = serde_json::from_slice(&manifest_bytes)
    .context("failed to parse package manifest")?;

  // Pick an ephemeral port.
  let listener = TcpListener::bind("127.0.0.1:0")?;
  let port = listener.local_addr()?.port();
  drop(listener);

  let zip_bytes = Arc::new(zip_bytes);
  thread::spawn(move || {
    let zip_bytes = zip_bytes;
    let archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes.as_slice()));
    let Ok(mut archive) = archive else {
      return;
    };
    let server = match Server::http(format!("127.0.0.1:{port}")) {
      Ok(s) => s,
      Err(_) => return,
    };

    for request in server.incoming_requests() {
      let mut rel = request.url().trim_start_matches('/');
      if rel.is_empty() {
        rel = "index.html";
      }
      if rel.contains("..") {
        let _ = request.respond(Response::from_string("Bad path").with_status_code(400));
        continue;
      }

      let mut buf = Vec::new();
      let mut file = match archive.by_name(rel) {
        Ok(f) => f,
        Err(_) => {
          let _ = request.respond(Response::from_string("Not found").with_status_code(404));
          continue;
        }
      };
      if std::io::Read::read_to_end(&mut file, &mut buf).is_err() {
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
      } else if rel.ends_with(".ico") {
        "image/x-icon"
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

      let resp = Response::from_data(buf)
        .with_status_code(StatusCode(200))
        .with_header(header);
      let _ = request.respond(resp);
    }
  });

  let start = manifest.start_path.trim_start_matches('/');
  let url = format!("http://127.0.0.1:{port}/{}", start);

  tauri::Builder::default()
    .setup(move |app| {
      if let Some(w) = app.get_webview_window("manager") {
        let _ = w.hide();
        let _ = w.close();
      }

      let w = tauri::WebviewWindowBuilder::new(app, "app", tauri::WebviewUrl::External(url.parse()?))
        .title(manifest.name.clone())
        .background_color(tauri::webview::Color(0, 0, 0, 255))
        .initialization_script(BLACK_SPINNER_INIT_SCRIPT)
        .visible(false)
        .build()?;
      if manifest.fullscreen {
        let _ = w.set_fullscreen(true);
        let _ = w.maximize();
      }
      let _ = w.show();

      let _ = w.set_focus();
      Ok(())
    })
    .invoke_handler(tauri::generate_handler![toggle_fullscreen])
    .run(tauri::generate_context!())
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

  Ok(())
}

pub fn export_packaged(
  project_dir: &Path,
  env: &str,
  out_exe: &Path,
  app_name: &str,
  fullscreen: bool,
) -> Result<PathBuf> {
  let dist_dir = crate::dev::bundle_env(project_dir, env).context("bundle failed")?;

  let manifest = PackageManifest {
    name: app_name.to_string(),
    start_path: "index.html".to_string(),
    fullscreen,
  };
  let manifest_bytes = serde_json::to_vec(&manifest)?;

  let zip_bytes = zip_dir(&dist_dir).context("failed to zip dist")?;

  let base_exe = if cfg!(windows) {
    // Preferred path: use embedded runtime stub bytes so we don't depend on any sidecar binaries.
    if runtime_stub::HAS_RUNTIME_STUB && !runtime_stub::RUNTIME_STUB_BYTES.is_empty() {
      fs::write(out_exe, runtime_stub::RUNTIME_STUB_BYTES)
        .with_context(|| format!("failed to write runtime stub to {}", out_exe.display()))?;
      None
    } else {
      // Fallback: use the currently running exe as base.
      Some(std::env::current_exe()?)
    }
  } else {
    let is_exe = out_exe
      .extension()
      .and_then(|s| s.to_str())
      .map(|s| s.eq_ignore_ascii_case("exe"))
      .unwrap_or(false);

    if is_exe {
      let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
      let candidates = [
        manifest_dir
          .join("target")
          .join("x86_64-pc-windows-msvc")
          .join("release")
          .join("TauronRuntime.exe"),
        manifest_dir
          .join("target")
          .join("x86_64-pc-windows-msvc")
          .join("release")
          .join("Tauron.exe"),
        manifest_dir
          .join("target")
          .join("x86_64-pc-windows-msvc")
          .join("debug")
          .join("TauronRuntime.exe"),
        manifest_dir
          .join("target")
          .join("x86_64-pc-windows-msvc")
          .join("debug")
          .join("Tauron.exe"),
        manifest_dir
          .join("..")
          .join("target-windows-msvc")
          .join("x86_64-pc-windows-msvc")
          .join("release")
          .join("TauronRuntime.exe"),
        manifest_dir
          .join("..")
          .join("target-windows-msvc")
          .join("x86_64-pc-windows-msvc")
          .join("release")
          .join("Tauron.exe"),
        manifest_dir
          .join("..")
          .join("target-windows-msvc")
          .join("x86_64-pc-windows-msvc")
          .join("debug")
          .join("TauronRuntime.exe"),
        manifest_dir
          .join("..")
          .join("target-windows-msvc")
          .join("x86_64-pc-windows-msvc")
          .join("debug")
          .join("Tauron.exe"),
      ];

      Some(
        candidates
        .into_iter()
        .find(|p| p.exists())
        .context("no prebuilt Tauron.exe found; run cargo xwin build first")?
      )
    } else {
      Some(std::env::current_exe()?)
    }
  };

  if let Some(base_exe) = base_exe {
    fs::copy(&base_exe, out_exe)
      .with_context(|| format!("failed to copy base exe from {}", base_exe.display()))?;
  }

  let mut f = fs::OpenOptions::new()
    .append(true)
    .open(out_exe)
    .with_context(|| format!("failed to open output exe {}", out_exe.display()))?;

  f.write_all(&zip_bytes)?;
  f.write_all(&manifest_bytes)?;
  f.write_all(TRAILER_MAGIC)?;
  f.write_all(&(zip_bytes.len() as u64).to_le_bytes())?;
  f.write_all(&(manifest_bytes.len() as u64).to_le_bytes())?;
  f.flush()?;

  Ok(out_exe.to_path_buf())
}
