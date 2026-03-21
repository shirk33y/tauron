fn main() {
  // Build stamp for troubleshooting (visible in UI via backend command).
  // Use unix timestamp seconds to avoid adding dependencies.
  let stamp = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs().to_string())
    .unwrap_or_else(|_| "0".to_string());
  println!("cargo:rustc-env=TAURON_BUILD_STAMP={}", stamp);

  // Embedded runtime stub for single-file exports (no sidecar binaries).
  // We try to locate a prebuilt TauronRuntime.exe (from a previous build step) and embed its bytes.
  // If not found, we still generate the module with an empty slice so compilation succeeds.
  let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR not set");
  let out_dir = std::path::PathBuf::from(out_dir);
  let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));

  let target_triple = std::env::var("TARGET").unwrap_or_default();
  let exe_name = "TauronRuntime.exe";
  let candidates = [
    manifest_dir
      .join("..")
      .join("target-windows-msvc")
      .join(&target_triple)
      .join("release")
      .join(exe_name),
    manifest_dir
      .join("..")
      .join("target-windows-msvc")
      .join(&target_triple)
      .join("debug")
      .join(exe_name),
    manifest_dir
      .join("target")
      .join(&target_triple)
      .join("release")
      .join(exe_name),
    manifest_dir
      .join("target")
      .join(&target_triple)
      .join("debug")
      .join(exe_name),
  ];

  let stub_src = candidates.into_iter().find(|p| p.exists());
  let stub_dst = out_dir.join("tauron_runtime_stub.exe");
  let has_stub = if let Some(src) = stub_src {
    let _ = std::fs::copy(src, &stub_dst);
    true
  } else {
    false
  };

  let runtime_stub_rs = out_dir.join("runtime_stub.rs");
  let runtime_stub_rs_contents = if has_stub {
    format!(
      "pub const HAS_RUNTIME_STUB: bool = true;\n\
pub const RUNTIME_STUB_BYTES: &[u8] = include_bytes!(\"{}\");\n",
      stub_dst.display()
    )
  } else {
    "pub const HAS_RUNTIME_STUB: bool = false;\npub const RUNTIME_STUB_BYTES: &[u8] = &[];\n".to_string()
  };
  std::fs::write(runtime_stub_rs, runtime_stub_rs_contents).expect("failed to write runtime_stub.rs");

  let icon_src_path = std::path::Path::new("icons/tauron-icon.png");
  let icon_path = std::path::Path::new("icons/icon.png");
  let ico_path = std::path::Path::new("icons/icon.ico");

  if let Some(parent) = icon_path.parent() {
    let _ = std::fs::create_dir_all(parent);
  }

  // If the user provided a custom icon, copy it to icons/icon.png (used by tauri::include_image!)
  // and (re)generate icons/icon.ico for Windows resource embedding.
  if icon_src_path.exists() {
    // Tauri's include_image! for PNG expects RGBA8.
    // Many PNGs are RGB/RGBa with different bit depths; normalize to RGBA8.
    let bytes = std::fs::read(icon_src_path).expect("failed to read tauron-icon.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("failed to decode png info");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
      .next_frame(&mut buf)
      .expect("failed to decode png frame");
    let raw = buf[..info.buffer_size()].to_vec();

    let pixel_count = (info.width as usize).saturating_mul(info.height as usize);
    let rgba = match info.color_type {
      png::ColorType::Rgba => raw,
      png::ColorType::Rgb => {
        // Expand RGB -> RGBA (opaque alpha)
        let mut out = Vec::with_capacity(pixel_count * 4);
        for px in raw.chunks_exact(3) {
          out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        out
      }
      png::ColorType::GrayscaleAlpha => {
        // GA -> RGBA
        let mut out = Vec::with_capacity(pixel_count * 4);
        for px in raw.chunks_exact(2) {
          out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
        }
        out
      }
      png::ColorType::Grayscale => {
        // G -> RGBA
        let mut out = Vec::with_capacity(pixel_count * 4);
        for &g in raw.iter() {
          out.extend_from_slice(&[g, g, g, 255]);
        }
        out
      }
      // With EXPAND this shouldn't happen, but keep a safe fallback.
      png::ColorType::Indexed => vec![0, 0, 0, 0],
    };

    // Re-encode as RGBA8 PNG.
    let mut out_png = Vec::new();
    {
      let w = std::io::BufWriter::new(std::io::Cursor::new(&mut out_png));
      let mut encoder = png::Encoder::new(w, info.width, info.height);
      encoder.set_color(png::ColorType::Rgba);
      encoder.set_depth(png::BitDepth::Eight);
      let mut writer = encoder
        .write_header()
        .expect("failed to write icon png header");
      writer
        .write_image_data(&rgba)
        .expect("failed to write icon png data");
    }
    std::fs::write(icon_path, &out_png).expect("failed to write icon.png");

    // IMPORTANT: don't overwrite an existing icon.ico (e.g. one generated externally).
    // This lets us keep higher-quality multi-size icons created by tools like ImageMagick.
    if ico_path.exists() {
      // Skip Rust-side ICO generation.
    } else {

    // Generate a simple 256x256 BGRA DIB icon entry for .ico.
    // This is windres-compatible and avoids PNG-compressed ICO entries.
    let mut rgba = rgba;

    // Ensure RGBA8.
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
      // Best-effort: png crate already expanded to output format, but if not, fall back to a dummy icon.
      rgba = vec![0, 0, 0, 0];
    }

    let src_w = info.width.max(1) as usize;
    let src_h = info.height.max(1) as usize;
    let dst_w = 256usize;
    let dst_h = 256usize;

    let mut bgra = vec![0u8; dst_w * dst_h * 4];
    for y in 0..dst_h {
      let sy = (y * src_h) / dst_h;
      for x in 0..dst_w {
        let sx = (x * src_w) / dst_w;
        let si = (sy * src_w + sx) * 4;
        let di = (y * dst_w + x) * 4;
        let r = *rgba.get(si).unwrap_or(&0);
        let g = *rgba.get(si + 1).unwrap_or(&0);
        let b = *rgba.get(si + 2).unwrap_or(&0);
        let a = *rgba.get(si + 3).unwrap_or(&0);
        // ICO BMP pixel data is BGRA.
        bgra[di] = b;
        bgra[di + 1] = g;
        bgra[di + 2] = r;
        bgra[di + 3] = a;
      }
    }

    // AND mask: 1-bit per pixel, padded to 32 bits per row. We'll set it all to 0 (opaque) and rely on alpha.
    let mask_row_bytes = ((dst_w + 31) / 32) * 4;
    let mask_bytes = mask_row_bytes * dst_h;
    let and_mask = vec![0u8; mask_bytes];

    // BITMAPINFOHEADER (40 bytes) + pixel data (bottom-up) + AND mask.
    let image_offset: u32 = 6 + 16;
    let bytes_in_res: u32 = 40 + (dst_w * dst_h * 4) as u32 + mask_bytes as u32;

    let mut ico = Vec::with_capacity((image_offset + bytes_in_res) as usize);
    // ICONDIR
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (icon)
    ico.extend_from_slice(&1u16.to_le_bytes()); // count
    // ICONDIRENTRY
    ico.push(0); // width (0 = 256)
    ico.push(0); // height (0 = 256)
    ico.push(0); // color count
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
    ico.extend_from_slice(&bytes_in_res.to_le_bytes()); // bytes in resource
    ico.extend_from_slice(&image_offset.to_le_bytes()); // image offset

    // BITMAPINFOHEADER
    ico.extend_from_slice(&40u32.to_le_bytes()); // header size
    ico.extend_from_slice(&(dst_w as i32).to_le_bytes()); // width
    ico.extend_from_slice(&((dst_h as i32) * 2).to_le_bytes()); // height (color + mask)
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
    ico.extend_from_slice(&0u32.to_le_bytes()); // compression (BI_RGB)
    ico.extend_from_slice(&((dst_w * dst_h * 4) as u32).to_le_bytes()); // size image
    ico.extend_from_slice(&0i32.to_le_bytes()); // x pixels per meter
    ico.extend_from_slice(&0i32.to_le_bytes()); // y pixels per meter
    ico.extend_from_slice(&0u32.to_le_bytes()); // colors used
    ico.extend_from_slice(&0u32.to_le_bytes()); // important colors

    // Pixel data must be bottom-up for DIB.
    for row in (0..dst_h).rev() {
      let start = row * dst_w * 4;
      let end = start + dst_w * 4;
      ico.extend_from_slice(&bgra[start..end]);
    }
    ico.extend_from_slice(&and_mask);

    std::fs::write(ico_path, &ico).expect("failed to write icon.ico");
    }
  }

  if !icon_path.exists() || !ico_path.exists() {

  // 1x1 transparent RGBA PNG (guaranteed RGBA for Tauri)
  let mut png_bytes = Vec::new();
  {
    let w = std::io::BufWriter::new(std::io::Cursor::new(&mut png_bytes));
    let mut encoder = png::Encoder::new(w, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
      .write_header()
      .expect("failed to write png header");
    // Single pixel: transparent
    writer
      .write_image_data(&[0, 0, 0, 0])
      .expect("failed to write png data");
  }

  std::fs::write(icon_path, &png_bytes).expect("failed to write icon.png");

  // Minimal windres-compatible ICO (classic BMP/DIB entry).
  // Some toolchains reject PNG-compressed ICO entries.
  let image_offset: u32 = 6 + 16;
  let bytes_in_res: u32 = 40 + 4 + 4; // BITMAPINFOHEADER + 1px BGRA + 1-row AND mask

  let mut ico = Vec::with_capacity((image_offset + bytes_in_res) as usize);
  // ICONDIR
  ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
  ico.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (icon)
  ico.extend_from_slice(&1u16.to_le_bytes()); // count
  // ICONDIRENTRY
  ico.push(1); // width
  ico.push(1); // height
  ico.push(0); // color count
  ico.push(0); // reserved
  ico.extend_from_slice(&1u16.to_le_bytes()); // planes
  ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
  ico.extend_from_slice(&bytes_in_res.to_le_bytes()); // bytes in resource
  ico.extend_from_slice(&image_offset.to_le_bytes()); // image offset

  // BITMAPINFOHEADER (40 bytes)
  ico.extend_from_slice(&40u32.to_le_bytes()); // header size
  ico.extend_from_slice(&1i32.to_le_bytes()); // width
  ico.extend_from_slice(&2i32.to_le_bytes()); // height (color + mask)
  ico.extend_from_slice(&1u16.to_le_bytes()); // planes
  ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
  ico.extend_from_slice(&0u32.to_le_bytes()); // compression (BI_RGB)
  ico.extend_from_slice(&4u32.to_le_bytes()); // size image
  ico.extend_from_slice(&0i32.to_le_bytes()); // x pixels per meter
  ico.extend_from_slice(&0i32.to_le_bytes()); // y pixels per meter
  ico.extend_from_slice(&0u32.to_le_bytes()); // colors used
  ico.extend_from_slice(&0u32.to_le_bytes()); // important colors

  // Pixel data (1x1 BGRA), transparent.
  ico.extend_from_slice(&[0, 0, 0, 0]);
  // AND mask (1-bit per pixel, padded to 32 bits per row). 1 = transparent.
  ico.extend_from_slice(&[0x80, 0x00, 0x00, 0x00]);

  std::fs::write(ico_path, &ico).expect("failed to write icon.ico");

  }

  // Embed Windows icon resources so Explorer shows the app icon.
  // Important: this must run for *target* Windows builds as well (e.g. cross-build via xwin).
  let target_is_windows = std::env::var("CARGO_CFG_TARGET_OS")
    .map(|v| v == "windows")
    .unwrap_or(false);
  if target_is_windows {
    if ico_path.exists() {
      let mut res = winres::WindowsResource::new();
      res.set_icon(ico_path.to_string_lossy().as_ref());
      // When cross-building on non-Windows hosts, rc.exe may not be available.
      // Only fail fast if the host is actually Windows.
      let host_is_windows = std::env::var("HOST")
        .map(|h| h.contains("windows"))
        .unwrap_or(false);
      if host_is_windows {
        res.compile().expect("failed to embed Windows icon resources");
      } else if let Err(e) = res.compile() {
        println!("cargo:warning=winres icon embedding skipped/failed: {e}");
      }
    }
  }

  tauri_build::build();
}
