#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[cfg(windows)]
fn write_win_log(msg: &str) {
  let path = std::env::var_os("TEMP")
    .map(std::path::PathBuf::from)
    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")))
    .join("tauron.log");
  let _ = std::fs::write(&path, msg);
}

#[cfg(windows)]
fn win_message_box(title: &str, message: &str) {
  fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
  }

  #[link(name = "user32")]
  extern "system" {
    fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, typ: u32) -> i32;
  }

  let title_w = to_wide(title);
  let msg_w = to_wide(message);
  unsafe {
    // MB_OK | MB_ICONERROR
    let _ = MessageBoxW(std::ptr::null_mut(), msg_w.as_ptr(), title_w.as_ptr(), 0x0000_0010);
  }
}

mod dev;
mod packaged;
mod ui;

#[derive(Parser, Debug)]
#[command(name = "tauron")]
#[command(about = "Tauron - single-executable builder for Tauri-style apps", long_about = None)]
struct Cli {
  #[command(subcommand)]
  command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
  /// Run development mode (build TS -> JS, serve, auto-reload)
  Dev {
    /// Path to app directory
    #[arg(default_value = ".")]
    path: String,
  },

  /// Export app as a single executable by appending the dist payload to a copy of Tauron
  Export {
    /// Output environment name (dev, prod, ...)
    #[arg(default_value = "prod")]
    env: String,

    /// Path to app directory
    #[arg(default_value = ".")]
    path: String,

    /// Output executable path
    out: String,
  },

  /// Bundle app into .tauron/<env>
  Bundle {
    /// Output environment name (dev, prod, ...)
    #[arg(default_value = "prod")]
    env: String,

    /// Path to app directory
    #[arg(default_value = ".")]
    path: String,
  },

  /// Open the Tauron manager UI (native webview)
  Ui,

  /// Build release (not implemented yet)
  Build,

  /// Create project (not implemented yet)
  Create {
    name: String,
  },
}

#[cfg(windows)]
fn main() -> Result<()> {
  std::panic::set_hook(Box::new(|info| {
    let msg = format!("panic: {info}");
    write_win_log(&msg);
    win_message_box("Tauron crashed", &msg);
  }));

  if packaged::has_packaged_payload().unwrap_or(false) {
    return packaged::run_packaged_runtime_only().context("packaged app failed");
  }

  let res = ui::run().context("tauron ui failed");

  if let Err(e) = &res {
    let msg = format!("{e:#}\n\nLog: %TEMP%\\tauron.log");
    write_win_log(&msg);
    win_message_box("Tauron error", &msg);
  }

  res
}

#[cfg(not(windows))]
fn main() -> Result<()> {
  if packaged::has_packaged_payload().unwrap_or(false) {
    return packaged::run_packaged().context("packaged app failed");
  }

  #[cfg(windows)]
  {
    std::panic::set_hook(Box::new(|info| {
      let msg = format!("panic: {info}");
      write_win_log(&msg);
      win_message_box("Tauron crashed", &msg);
    }));
  }

  let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();

  let cli = if argv.len() <= 1 {
    Cli {
      command: Commands::Ui,
    }
  } else {
    Cli::try_parse_from(argv).map_err(|e| anyhow::anyhow!(e.to_string()))?
  };

  let res = match cli.command {
    Commands::Dev { path } => dev::run(&path).context("tauron dev failed"),
    Commands::Bundle { env, path } => {
      let project_dir = std::path::PathBuf::from(path).canonicalize()?;
      let out_dir = dev::bundle_env(&project_dir, &env).context("tauron bundle failed")?;
      println!("{}", out_dir.display());
      Ok(())
    }
    Commands::Export { env, path, out } => {
      let project_dir = std::path::PathBuf::from(path).canonicalize()?;
      let out_exe = std::path::PathBuf::from(out);
      let name = project_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Tauron App")
        .to_string();
      let out_path = packaged::export_packaged(&project_dir, &env, &out_exe, &name, false)
        .context("tauron export failed")?;
      println!("{}", out_path.display());
      Ok(())
    }
    Commands::Ui => ui::run().context("tauron ui failed"),
    Commands::Build => {
      println!("tauron build: not implemented yet");
      Ok(())
    }
    Commands::Create { name: _ } => {
      println!("tauron create: not implemented yet");
      Ok(())
    }
  };

  #[cfg(windows)]
  if let Err(e) = &res {
    let msg = format!("{e:#}\n\nLog: %TEMP%\\tauron.log");
    write_win_log(&msg);
    win_message_box("Tauron error", &msg);
  }

  res
}
