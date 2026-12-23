use std::{env, fs, path::PathBuf};

// A Win32 .res record with numeric type and name, aligned to a DWORD.
fn resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    for word in [0xffff, kind, 0xffff, id] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon5.png");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }

    let source = image::open("assets/icon5.png").expect("No se pudo leer assets/icon5.png");
    let icon = if source.width() > 256 || source.height() > 256 {
        source.resize(256, 256, image::imageops::FilterType::Lanczos3)
    } else {
        source
    }
    .into_rgba8();
    let mut png = Vec::new();
    icon.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("No se pudo codificar el icono");
    // Windows encodes a 256-pixel dimension as zero in a group icon entry.
    let mut group = vec![
        0,
        0,
        1,
        0,
        1,
        0,
        icon.width() as u8,
        icon.height() as u8,
        0,
        0,
    ];
    group.extend_from_slice(&[1, 0, 32, 0]); // one plane, 32-bit RGBA
    group.extend_from_slice(&(png.len() as u32).to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes()); // RT_ICON id

    let mut res = Vec::new();
    resource(&mut res, 0, 0, &[]); // Required empty header
    resource(&mut res, 3, 1, &png); // RT_ICON
    resource(&mut res, 14, 1, &group); // RT_GROUP_ICON
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("icon.res");
    fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
