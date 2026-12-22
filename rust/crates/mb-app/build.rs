//! Compiles the Slint UI, stamps the build (`MB_BUILD`, like C# InformationalVersion), builds the UAC helper into
//! `res/`, checks the files the exe packs, and links the icon and manifest as a Windows resource (.res written here,
//! so no rc.exe is needed).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_MANIFEST: u16 = 24;

fn main() {
    slint_build::compile("ui/app.slint").expect("Slint UI did not compile");
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let res = dir.join("res");

    // A new stamp whenever this crate's code changes (C# stamps every build).
    for p in ["src", "../mb-core/src", "../mb-win/src", "../../Cargo.toml", "../../Cargo.lock"] {
        println!("cargo:rerun-if-changed={p}");
    }
    println!("cargo:rustc-env=MB_BUILD={}+{}", std::env::var("CARGO_PKG_VERSION").unwrap(), stamp());

    uac_helper(&dir.join("../../../src/MonitorBridge.UacHelper"), &res.join("MonitorBridge.UacHelper.exe"));
    for f in ["monitor-bridge.streamDeckPlugin", "app.ico", "app.manifest"] {
        let p = res.join(f);
        println!("cargo:rerun-if-changed={}", p.display());
        assert!(p.is_file(), "missing {} (the Stream Deck plugin comes from streamdeck/: npm run pack)", p.display());
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.res");
    fs::write(&out, resources(&fs::read(res.join("app.ico")).unwrap(), &fs::read(res.join("app.manifest")).unwrap())).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// Local time as yyyyMMdd.HHmm.
fn stamp() -> String {
    let out = Command::new("powershell").args(["-NoProfile", "-Command", "Get-Date -Format yyyyMMdd.HHmm"]).output().expect("powershell for the build time");
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(s.len() == 13, "unexpected build time {s:?}");
    s
}

fn modified(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Its own top-level sources plus the files its csproj links in (`<Compile Include="..\..."`).
fn helper_sources(src: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(src)
        .unwrap_or_else(|e| panic!("{}: {e}", src.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "cs" || x == "csproj" || x == "manifest"))
        .collect();
    let csproj = fs::read_to_string(src.join("MonitorBridge.UacHelper.csproj")).expect("UacHelper csproj");
    for part in csproj.split("<Compile Include=\"").skip(1) {
        let rel = part.split('"').next().unwrap().replace('\\', "/");
        let p = src.join(rel);
        assert!(p.is_file(), "UacHelper csproj links a missing file {}", p.display());
        v.push(p);
    }
    v
}

/// Builds the .NET Framework helper (as MonitorBridge.csproj does) when any source is newer than our copy.
fn uac_helper(src: &Path, out: &Path) {
    let sources = helper_sources(src);
    for s in &sources {
        println!("cargo:rerun-if-changed={}", s.display());
    }
    let newest = sources.iter().filter_map(|s| modified(s)).max();
    if modified(out).is_some_and(|o| Some(o) >= newest) {
        return;
    }
    let built = Command::new("dotnet").args(["build", "-c", "Release", "-nologo", "-v", "q"]).arg(src).status().is_ok_and(|s| s.success());
    // Never embed a helper older than its sources.
    assert!(built, "dotnet build of {} failed (needs the .NET SDK); {} would be stale", src.display(), out.display());
    let exe = src.join("bin/Release/net48/MonitorBridge.UacHelper.exe");
    fs::copy(&exe, out).unwrap_or_else(|e| panic!("{} -> {}: {e}", exe.display(), out.display()));
    // The copy keeps the build's time, which an up-to-date dotnet build leaves old; mark it current.
    fs::File::options().write(true).open(out).and_then(|f| f.set_modified(SystemTime::now())).unwrap();
}

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// One entry of a .res file: header with numeric type and name, then the data padded to 4 bytes.
fn entry(v: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    u32le(v, data.len() as u32);
    u32le(v, 32);
    u16le(v, 0xFFFF);
    u16le(v, kind);
    u16le(v, 0xFFFF);
    u16le(v, name);
    u32le(v, 0); // data version
    u16le(v, 0x1030); // moveable, pure, discardable
    u16le(v, 0x0409);
    u32le(v, 0);
    u32le(v, 0);
    v.extend_from_slice(data);
    v.resize(v.len().next_multiple_of(4), 0);
}

/// The exe icon (every image of the .ico, group 1) and the manifest (id 1).
fn resources(ico: &[u8], manifest: &[u8]) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 0, 32, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0];
    v.resize(32, 0); // the empty first entry every .res starts with
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let e = &ico[6 + 16 * i as usize..][..16];
        let size = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
        let at = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        entry(&mut v, RT_ICON, i + 1, &ico[at..at + size]);
        group.extend_from_slice(&e[..12]);
        u16le(&mut group, i + 1);
    }
    entry(&mut v, RT_GROUP_ICON, 1, &group);
    entry(&mut v, RT_MANIFEST, 1, manifest);
    v
}
