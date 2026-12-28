//! Puts the app icon and the file details into featherclip.exe: the icon
//! Explorer, the taskbar and Alt+Tab show, and the name Task Manager lists.
//!
//! These travel in a .res file handed to the linker. The format is simple
//! enough to write here, which saves needing a resource compiler to build.
//! The icon itself is drawn by the app: `featherclip.exe --icon
//! assets\featherclip.ico` writes it again if the drawing changes.

use std::path::PathBuf;
use std::{env, fs};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/featherclip.ico");
    // Only Microsoft's linker takes a .res file as it is.
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // Without the icon file the exe still builds, with no icon, which is
    // what it takes to draw the file the first time.
    let Ok(ico) = fs::read("assets/featherclip.ico") else {
        println!("cargo:warning=assets/featherclip.ico is missing, so the exe gets no icon");
        return;
    };
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
    let long = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]) as usize;

    // Every .res file opens with an empty entry.
    let mut res = vec![0, 0, 0, 0, 32, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0];
    res.extend([0u8; 16]);

    // An .ico file is a list of pictures. In an exe each picture is its own
    // resource and a "group" lists them, in the same layout as the file's
    // own list but naming a resource instead of a place in the file.
    let count = word(4);
    let mut group = vec![0, 0, 1, 0];
    group.extend((count as u16).to_le_bytes());
    for i in 0..count {
        let item = 6 + 16 * i;
        let (len, at) = (long(item + 8), long(item + 12));
        entry(&mut res, RT_ICON, i as u16 + 1, &ico[at..at + len]);
        group.extend(&ico[item..item + 12]);
        group.extend((i as u16 + 1).to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, &group);
    entry(&mut res, RT_VERSION, 1, &version());

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("featherclip.res");
    fs::write(&out, res).expect("could not write the resource file");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// One resource: a 32-byte header, then the data, padded to four bytes.
fn entry(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    res.extend([0xFF, 0xFF]);
    res.extend(kind.to_le_bytes());
    res.extend([0xFF, 0xFF]);
    res.extend(id.to_le_bytes());
    res.extend(0u32.to_le_bytes()); // data version
    res.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
    res.extend(0x0409u16.to_le_bytes()); // US English
    res.extend([0u8; 8]); // version, characteristics
    res.extend(data);
    pad(res);
}

fn pad(bytes: &mut Vec<u8>) {
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
}

/// One node of the version resource: its own length, the length and kind
/// of its value, its name, the value, then the nodes inside it.
fn node(name: &str, value: &[u8], value_len: usize, text: bool, inside: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend((value_len as u16).to_le_bytes());
    b.extend((text as u16).to_le_bytes());
    b.extend(utf16(name));
    pad(&mut b);
    b.extend(value);
    for child in inside {
        pad(&mut b);
        b.extend(child);
    }
    let len = (b.len() as u16).to_le_bytes();
    b[..2].copy_from_slice(&len);
    b
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn version() -> Vec<u8> {
    let text = env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts = text.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    let (major, minor, patch) = (next(), next(), next());
    let (high, low) = (major << 16 | minor, patch << 16);
    let fixed: Vec<u8> = [0xFEEF_04BD, 0x0001_0000, high, low, high, low, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0].into_iter().flat_map(u32::to_le_bytes).collect();

    let string = |name: &str, value: &str| node(name, &utf16(value), value.encode_utf16().count() + 1, true, &[]);
    let strings = [
        string("CompanyName", "Psy Labs"),
        string("FileDescription", "Featherclip"),
        string("FileVersion", &text),
        string("InternalName", "featherclip"),
        string("LegalCopyright", "Copyright (c) 2026 Psy Labs. MIT License."),
        string("OriginalFilename", "featherclip.exe"),
        string("ProductName", "Featherclip"),
        string("ProductVersion", &text),
    ];
    // 0409 is US English, 04B0 is Unicode.
    let table = node("040904B0", &[], 0, true, &strings);
    let translation = node("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    node("VS_VERSION_INFO", &fixed, fixed.len(), false, &[node("StringFileInfo", &[], 0, true, &[table]), node("VarFileInfo", &[], 0, true, &[translation])])
}
