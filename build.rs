//! Compiles the shaders to bytecode and the resources (icon, version, manifest)
//! into the executable, so nothing has to be compiled or found at run time.

use std::{env, ffi::CString, fs, path::Path, process::Command, slice};

use windows::{
    Win32::Graphics::Direct3D::{Fxc::*, ID3DBlob},
    core::PCSTR,
};

const SHADERS: &str = "src/ui/shaders.hlsl";
const ENTRIES: [&str; 7] = ["vs_full", "ps_scene", "vs_mote", "ps_mote", "ps_down", "ps_up", "ps_final"];

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);

    println!("cargo:rerun-if-changed={SHADERS}");
    let source = fs::read(SHADERS).unwrap();
    for entry in ENTRIES {
        fs::write(out.join(format!("{entry}.cso")), compile(&source, entry)).unwrap();
    }

    println!("cargo:rerun-if-changed=assets");
    let object = out.join("resources.o");
    let status = Command::new("windres")
        .args(["--codepage=65001", "-I", "assets", "assets/app.rc", "-O", "coff", "-o"])
        .arg(&object)
        .status()
        .expect("windres (part of MinGW-w64) must be on PATH");
    assert!(status.success(), "windres failed");
    for kind in ["bins", "tests"] {
        println!("cargo:rustc-link-arg-{kind}={}", object.display());
    }
}

fn compile(source: &[u8], entry: &str) -> Vec<u8> {
    let name = CString::new(entry).unwrap();
    let target = if entry.starts_with("vs") { "vs_5_0\0" } else { "ps_5_0\0" };
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR(c"shaders.hlsl".as_ptr().cast()),
            None,
            None,
            PCSTR(name.as_ptr().cast()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    let bytes = |blob: &ID3DBlob| unsafe {
        slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
    };
    if let Err(error) = result {
        let log = errors.as_ref().map(bytes).unwrap_or_default();
        panic!("{entry}: {error}\n{}", String::from_utf8_lossy(&log));
    }
    bytes(&code.unwrap())
}
