use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use serde::Deserialize;
use std::{
  fs,
  io::Read,
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
  },
  thread,
  time::Duration,
};
use tiny_http::{Header, Response, Server, StatusCode};

use pathdiff::diff_paths;
use rolldown::{
  Bundler, BundlerOptions, BundlerTransformOptions, CodeSplittingMode, Either, InputItem,
  JsxOptions, ModuleType, OutputFormat, TreeshakeOptions,
};
use rustc_hash::FxHashMap;

#[derive(Debug, Deserialize)]
struct TauriConf {
  package: Option<TauriPackage>,
}

#[derive(Debug, Deserialize)]
struct TauriPackage {
  #[serde(rename = "productName")]
  product_name: Option<String>,
}

fn read_tauri_conf(project_dir: &Path) -> Result<Option<TauriConf>> {
  let conf_path = project_dir.join("src-tauri").join("tauri.conf.json");
  if !conf_path.exists() {
    return Ok(None);
  }
  let content = fs::read_to_string(conf_path)?;
  Ok(Some(serde_json::from_str(&content)?))
}

fn find_root_index_module(project_dir: &Path) -> Option<PathBuf> {
  let candidates = [
    project_dir.join("index.tsx"),
    project_dir.join("index.ts"),
    project_dir.join("index.jsx"),
    project_dir.join("index.js"),
  ];
  candidates.into_iter().find(|p| p.exists())
}

fn copy_static_assets(project_dir: &Path, out_dir: &Path) -> Result<()> {
  copy_static_assets_with_options(project_dir, out_dir, false)
}

fn copy_static_assets_with_options(project_dir: &Path, out_dir: &Path, include_js_css: bool) -> Result<()> {
  fn should_skip_dir(name: &str) -> bool {
    matches!(name, "node_modules" | ".tauron" | "dist" | "target" | ".git")
  }

  fn should_skip_file(path: &Path, include_js_css: bool) -> bool {
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
      let e = ext.to_ascii_lowercase();
      if matches!(e.as_str(), "ts" | "tsx") {
        return true;
      }
      if !include_js_css {
        if matches!(e.as_str(), "js" | "jsx" | "mjs" | "cjs" | "map" | "css") {
          return true;
        }
      }
    }
    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
      if name == "index.html" || name == "tauron.json" || name == "package.json" {
        return true;
      }
    }
    false
  }

  fn rec(src_dir: &Path, base: &Path, out_dir: &Path, include_js_css: bool) -> Result<()> {
    for ent in fs::read_dir(src_dir)? {
      let ent = ent?;
      let p = ent.path();
      let rel = p.strip_prefix(base).unwrap_or(&p);
      if ent.file_type()?.is_dir() {
        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
          if should_skip_dir(name) {
            continue;
          }
        }
        rec(&p, base, out_dir, include_js_css)?;
      } else {
        if should_skip_file(&p, include_js_css) {
          continue;
        }
        let dst = out_dir.join(rel);
        if let Some(parent) = dst.parent() {
          fs::create_dir_all(parent)?;
        }
        fs::copy(&p, &dst).with_context(|| format!("failed to copy asset {}", rel.display()))?;
      }
    }
    Ok(())
  }

  rec(project_dir, project_dir, out_dir, include_js_css)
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

fn bundle_with_rolldown(project_dir: &Path, out_dir: &Path, entry: &Path) -> Result<()> {
  fs::create_dir_all(out_dir)?;

  let entry_import = diff_paths(entry, project_dir)
    .unwrap_or_else(|| entry.to_path_buf())
    .to_string_lossy()
    .to_string();

  let mut module_types: FxHashMap<String, ModuleType> = FxHashMap::default();
  module_types.insert(".js".into(), ModuleType::Js);
  module_types.insert(".jsx".into(), ModuleType::Jsx);
  module_types.insert(".ts".into(), ModuleType::Ts);
  module_types.insert(".tsx".into(), ModuleType::Tsx);
  module_types.insert(".mjs".into(), ModuleType::Js);
  module_types.insert(".cjs".into(), ModuleType::Js);
  module_types.insert(".json".into(), ModuleType::Json);
  module_types.insert(".css".into(), ModuleType::Css);

  for ext in [
    "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "mp4", "webm", "mp3", "wav", "ogg",
    "ttf", "otf", "woff", "woff2",
  ] {
    module_types.insert(format!(".{ext}"), ModuleType::Asset);
  }

  let transform = BundlerTransformOptions {
    jsx: Some(Either::Right(JsxOptions {
      runtime: Some("classic".into()),
      pragma: Some("__tauron_h".into()),
      pragma_frag: Some("__tauron_frag".into()),
      development: Some(true),
      ..Default::default()
    })),
    ..Default::default()
  };

  let options = BundlerOptions {
    input: Some(vec![InputItem {
      name: Some("main".into()),
      import: entry_import,
    }]),
    cwd: Some(project_dir.to_path_buf()),
    dir: Some(out_dir.to_string_lossy().to_string()),
    format: Some(OutputFormat::Esm),
    entry_filenames: Some("bundle.js".to_string().into()),
    css_entry_filenames: Some("bundle.css".to_string().into()),
    asset_filenames: Some("assets/[name][extname]".to_string().into()),
    module_types: Some(module_types),
    treeshake: TreeshakeOptions::Boolean(true),
    code_splitting: Some(CodeSplittingMode::Bool(false)),
    transform: Some(transform),
    ..Default::default()
  };

  let mut bundler = Bundler::new(options)?;
  let rt = tokio::runtime::Runtime::new()?;
  rt.block_on(async { bundler.write().await })?;

  Ok(())
}

fn build_ts_to_js(project_dir: &Path, out_dir: &Path) -> Result<()> {
  let src_dir = project_dir.join("src");
  let entry_candidates = [
    src_dir.join("main.tsx"),
    src_dir.join("main.ts"),
    src_dir.join("main.jsx"),
    src_dir.join("main.js"),
  ];

  let entry = entry_candidates
    .into_iter()
    .find(|p| p.exists())
    .with_context(|| format!("missing entry file (expected one of): src/main.tsx, src/main.ts, src/main.jsx, src/main.js"))?;

  bundle_with_rolldown(project_dir, out_dir, &entry)
}

fn write_index_html(project_dir: &Path, out_dir: &Path, title: &str, inject_reload: bool) -> Result<()> {
  let input = project_dir.join("index.html");

  let html = if input.exists() {
    fs::read_to_string(&input)?
  } else {
    format!(
      "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><div id=\"app\"></div></body></html>",
      title
    )
  };

  // If the bundler produced CSS, link it early in <head>.
  let css_link = if out_dir.join("bundle.css").exists() {
    Some("<link rel=\"stylesheet\" href=\"/bundle.css\">".to_string())
  } else {
    None
  };

  let html = if let Some(link) = css_link {
    if html.to_ascii_lowercase().contains("</head>") {
      html.replacen("</head>", &format!("{}\n</head>", link), 1)
    } else {
      format!("{}{}", link, html)
    }
  } else {
    html
  };

  // We keep it simple: we always inject our entry at the end of <body>
  let mut inject = String::from(
    r#"
<script>
// Minimal JSX runtime (so TSX/JSX works without React)
(function(){
  function append(parent, child){
    if (child == null || child === false) return;
    if (Array.isArray(child)) { child.forEach(c => append(parent, c)); return; }
    if (child instanceof Node) { parent.appendChild(child); return; }
    parent.appendChild(document.createTextNode(String(child)));
  }
  window.__tauron_h = function(type, props){
    props = props || {};
    var children = Array.prototype.slice.call(arguments, 2);
    if (typeof type === 'function') return type(Object.assign({}, props, { children: children }));
    var el = document.createElement(type);
    Object.keys(props).forEach(function(k){
      var v = props[k];
      if (k === 'children' || v == null) return;
      if (k === 'className') { el.setAttribute('class', v); return; }
      if (k.startsWith('on') && typeof v === 'function') { el.addEventListener(k.slice(2).toLowerCase(), v); return; }
      el.setAttribute(k, v);
    });
    children.forEach(function(c){ append(el, c); });
    return el;
  };
  window.__tauron_frag = function(props){ return (props && props.children) || []; };
})();
</script>
<script type="module" src="/bundle.js"></script>
"#,
  );

  if inject_reload {
    inject.push_str(
      r#"
<script>
(async () => {
  let v = await (await fetch('/__tauron_version')).text();
  setInterval(async () => {
    const nv = await (await fetch('/__tauron_version')).text();
    if (nv !== v) location.reload();
  }, 500);
})();
</script>
"#,
    );
  }

  let out = if html.contains("</body>") {
    html.replacen("</body>", &format!("{}\n</body>", inject), 1)
  } else {
    format!("{}{}", html, inject)
  };

  fs::write(out_dir.join("index.html"), out)?;
  Ok(())
}

fn build_root_index_module_app(project_dir: &Path, out_dir: &Path, title: &str) -> Result<()> {
  let _ = project_dir;
  let _ = out_dir;
  let _ = title;
  anyhow::bail!(
    "tauron: root index.ts(x) mode is temporarily disabled (requires Node for html(env)). Provide index.html + src/main.* for now."
  )
}

fn inject_reload_into_html(html: &str) -> String {
  let inject = r#"<script>
(async () => {
  let v = await (await fetch('/__tauron_version', { cache: 'no-store' })).text();
  setInterval(async () => {
    const nv = await (await fetch('/__tauron_version', { cache: 'no-store' })).text();
    if (nv !== v) location.reload();
  }, 500);
})();
</script>
"#;

  if html.contains("</body>") {
    html.replacen("</body>", &format!("{}\n</body>", inject), 1)
  } else {
    format!("{}\n{}", html, inject)
  }
}

fn serve(out_dir: PathBuf, version: Arc<AtomicU64>) -> Result<()> {
  let server = Server::http("127.0.0.1:3000").map_err(|e| anyhow::anyhow!(e.to_string()))?;
  println!("   Server: http://127.0.0.1:3000");

  for request in server.incoming_requests() {
    let url = request.url();

    if url == "/__tauron_version" {
      let body = version.load(Ordering::SeqCst).to_string();
      let resp = Response::from_string(body)
        .with_status_code(StatusCode(200))
        .with_header(
          Header::from_bytes(&b"Content-Type"[..], &b"text/plain"[..])
            .map_err(|_| anyhow::anyhow!("failed to build response header"))?,
        );
      let _ = request.respond(resp);
      continue;
    }

    let rel = if url == "/" { "index.html" } else { &url[1..] };
    let path = out_dir.join(rel);

    if !path.exists() {
      let _ = request.respond(Response::from_string("Not found").with_status_code(404));
      continue;
    }

    let mut f = fs::File::open(&path)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;

    let content_type = if rel.ends_with(".html") {
      "text/html"
    } else if rel.ends_with(".js") || rel.ends_with(".mjs") {
      "application/javascript"
    } else if rel.ends_with(".css") {
      "text/css"
    } else if rel.ends_with(".svg") {
      "image/svg+xml"
    } else if rel.ends_with(".png") {
      "image/png"
    } else if rel.ends_with(".jpg") || rel.ends_with(".jpeg") {
      "image/jpeg"
    } else if rel.ends_with(".gif") {
      "image/gif"
    } else if rel.ends_with(".webp") {
      "image/webp"
    } else if rel.ends_with(".ico") {
      "image/x-icon"
    } else {
      "application/octet-stream"
    };

    let resp = Response::from_data(buf)
      .with_status_code(200)
      .with_header(
        Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes())
          .map_err(|_| anyhow::anyhow!("failed to build response header"))?,
      );
    let _ = request.respond(resp);
  }

  Ok(())
}

pub fn build(project_dir: &Path) -> Result<PathBuf> {
  bundle_env(project_dir, "dev")
}

pub fn bundle_env(project_dir: &Path, env: &str) -> Result<PathBuf> {
  let out_dir = project_dir.join(".tauron").join(env);

  let conf = read_tauri_conf(project_dir)?;
  let title = conf
    .as_ref()
    .and_then(|c| c.package.as_ref())
    .and_then(|p| p.product_name.clone())
    .unwrap_or_else(|| "Tauron App".to_string());

  let src_main_exists = project_dir.join("src").join("main.tsx").exists()
    || project_dir.join("src").join("main.ts").exists()
    || project_dir.join("src").join("main.jsx").exists()
    || project_dir.join("src").join("main.js").exists();

  let root_index_mode = !project_dir.join("index.html").exists() && find_root_index_module(project_dir).is_some();

  let static_html_mode = if !src_main_exists && !root_index_mode {
    let idx = project_dir.join("index.html");
    if idx.exists() {
      let html = fs::read_to_string(&idx).unwrap_or_default().to_ascii_lowercase();
      let has_script_js = html.contains("<script") && html.contains(".js");
      let has_css = html.contains("rel=\"stylesheet\"") && html.contains(".css");
      // Heuristic: if index.html references JS/CSS files directly, treat as static site.
      // This supports projects like DeckJack without requiring Vite or build steps.
      has_script_js || has_css
    } else {
      false
    }
  } else {
    false
  };

  if src_main_exists {
    build_ts_to_js(project_dir, &out_dir)?;
    write_index_html(project_dir, &out_dir, &title, env == "dev")?;
    copy_static_assets(project_dir, &out_dir)?;
  } else if root_index_mode {
    build_root_index_module_app(project_dir, &out_dir, &title)?;
  } else {
    let idx = project_dir.join("index.html");
    anyhow::ensure!(idx.exists(), "missing index.html (and no src/main.* or index.ts(x) entry)");
    if static_html_mode {
      // For static sites we want a clean, deterministic output directory.
      // Otherwise older builds might be missing JS/CSS files due to previous skip rules.
      let _ = fs::remove_dir_all(&out_dir);
    }
    fs::create_dir_all(&out_dir)?;
    fs::copy(&idx, out_dir.join("index.html"))?;
    if static_html_mode {
      let _ = fs::write(out_dir.join(".tauron_static"), b"1");
      if env == "dev" {
        if let Ok(html) = fs::read_to_string(out_dir.join("index.html")) {
          let injected = inject_reload_into_html(&html);
          let _ = fs::write(out_dir.join("index.html"), injected);
        }
      }
      copy_static_assets_with_options(project_dir, &out_dir, true)?;
    } else {
      copy_static_assets(project_dir, &out_dir)?;
    }
  }

  Ok(out_dir)
}

pub fn run(path: &str) -> Result<()> {
  let project_dir = PathBuf::from(path).canonicalize()?;

  println!("⚡ tauron dev");
  println!("   Project: {}", project_dir.display());

  // initial build
  let out_dir = build(&project_dir)?;

  let version = Arc::new(AtomicU64::new(1));

  // server thread
  {
    let out_dir = out_dir.clone();
    let version = version.clone();
    thread::spawn(move || {
      if let Err(e) = serve(out_dir, version) {
        eprintln!("server error: {:#}", e);
      }
    });
  }

  // open
  let _ = open::that("http://127.0.0.1:3000");

  // watcher thread
  {
    let project_dir_for_watch = project_dir.clone();
    let project_dir_for_build = project_dir.clone();
    let version_for_build = version.clone();

    thread::spawn(move || {
      let watch_root_for_callback = project_dir_for_watch;
      let watch_root_for_watch = watch_root_for_callback.clone();

      let mut watcher = notify::recommended_watcher(move |res: std::result::Result<notify::Event, notify::Error>| {
        if let Ok(ev) = res {
          if ev
            .paths
            .iter()
            .all(|p| should_ignore_watch_event(&watch_root_for_callback, p))
          {
            return;
          }

          // naive debounce
          thread::sleep(Duration::from_millis(50));

          let do_build = || -> Result<()> {
            let _ = build(&project_dir_for_build)?;
            Ok(())
          };

          if let Err(e) = do_build() {
            eprintln!("build error: {:#}", e);
            return;
          }
          version_for_build.fetch_add(1, Ordering::SeqCst);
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

  println!("   Watching for changes... (Ctrl+C to stop)");

  // Keep main alive
  loop {
    thread::sleep(Duration::from_secs(3600));
  }
}
