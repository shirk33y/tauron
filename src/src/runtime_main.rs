#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result};

#[cfg(windows)]
fn write_win_log(msg: &str) {
  let path = std::env::var_os("TEMP")
    .map(std::path::PathBuf::from)
    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")))
    .join("tauron-runtime.log");
  let _ = std::fs::write(&path, msg);
}

#[cfg(windows)]
fn win_message_box(title: &str, message: &str) {
  fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
  }

  #[link(name = "user32")]
  extern "system" {
    fn MessageBoxW(
      hwnd: *mut core::ffi::c_void,
      text: *const u16,
      caption: *const u16,
      typ: u32,
    ) -> i32;
  }

  let title_w = to_wide(title);
  let msg_w = to_wide(message);
  unsafe {
    // MB_OK | MB_ICONERROR
    let _ = MessageBoxW(std::ptr::null_mut(), msg_w.as_ptr(), title_w.as_ptr(), 0x0000_0010);
  }
}

mod packaged;
mod dev;

#[cfg(windows)]
fn main() -> Result<()> {
  std::panic::set_hook(Box::new(|info| {
    let msg = format!("panic: {info}");
    write_win_log(&msg);
    win_message_box("TauronRuntime crashed", &msg);
  }));

  let res = (|| {
    if packaged::has_packaged_payload().unwrap_or(false) {
      return packaged::run_packaged_runtime_only().context("packaged app failed");
    }

    anyhow::bail!("TauronRuntime: no packaged payload")
  })();

  if let Err(e) = &res {
    let msg = format!("{e:#}\n\nLog: %TEMP%\\tauron-runtime.log");
    write_win_log(&msg);
    win_message_box("TauronRuntime error", &msg);
  }

  res
}

#[cfg(not(windows))]
fn main() -> Result<()> {
  if packaged::has_packaged_payload().unwrap_or(false) {
    return packaged::run_packaged_runtime_only().context("packaged app failed");
  }

  anyhow::bail!("TauronRuntime: no packaged payload")
}
