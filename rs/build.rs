// 构建脚本：用 Windows SDK 的 rc.exe 把图标和版本信息编进 exe（找不到 rc.exe 就跳过）
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin") {
        for ent in rd.flatten() {
            let p = ent.path().join("x64").join("rc.exe");
            if p.exists() {
                found.push(p);
            }
        }
    }
    found.sort();
    found.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=../assets/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found; skip exe icon/version resource");
        return;
    };
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("app.res");
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/c")
        .arg("65001")
        .arg("/fo")
        .arg(&out)
        .arg("app.rc")
        .status();
    match status {
        Ok(s) if s.success() && out.exists() => {
            println!("cargo:rustc-link-arg={}", out.display());
        }
        _ => println!("cargo:warning=rc.exe failed; skip exe icon/version resource"),
    }
}