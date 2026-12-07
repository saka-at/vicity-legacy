use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // The resource script is written here rather than kept in the repository
    // (the asset policy takes no `.rc` files): the icon as resource 1, which
    // the launcher and the game window load.
    let icon = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("assets").join("logo.ico");
    let script = out_dir.join("icon.rc");
    std::fs::write(&script, format!("1 ICON \"{}\"\n", icon.display().to_string().replace('\\', "/")))
        .expect("writing Vicity's icon resource script");
    let out = out_dir.join("vicity.res");
    let run = |rc: PathBuf| Command::new(rc).args(["/nologo", "/fo"]).arg(&out).arg(&script).status();
    let status = run("rc.exe".into()).or_else(|err| {
        let kits = PathBuf::from(env::var_os("ProgramFiles(x86)").ok_or(err)?).join("Windows Kits/10/bin");
        let mut tools: Vec<_> = kits.read_dir()?.flatten().map(|d| d.path().join("x64/rc.exe")).filter(|p| p.is_file()).collect();
        tools.sort();
        run(tools.pop().expect("Windows SDK resource compiler"))
    }).expect("running the Windows SDK resource compiler");
    assert!(status.success(), "compiling Vicity's icon resource");
    println!("cargo:rustc-link-arg-bin=victory={}", out.display());
    // Unoptimised builds (the tests') need a little more than the default
    // 1 MB of main-thread stack: with the diagnostics feature the command
    // line's handling passes it ("thread 'main' has overflowed its stack"
    // in tests/census.rs). Optimised builds keep the default.
    if env::var("PROFILE").as_deref() == Ok("debug") && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=victory=/STACK:8388608");
    }
}
