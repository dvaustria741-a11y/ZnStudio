use std::env;
use std::path::Path;

fn main() {
    if env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "wasm32" {
        return;
    }
    let luau = Path::new("../../vendor/luau0-src/luau");
    let analysis = Path::new("../../vendor/luau-analysis");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .warnings(false)
        .debug(false)
        .define("LUA_API", "extern \"C\"")
        .define("LUACODE_API", "extern \"C\"")
        .define("NDEBUG", None)
        .include(analysis.join("include"));
    if env::var("OPT_LEVEL").as_deref() == Ok("0") {
        build.opt_level(2);
    }
    if build.get_compiler().is_like_msvc() {
        build.flag("/EHs").flag("/bigobj");
    }
    println!("cargo:rerun-if-env-changed=LUAU_CXXFLAGS");
    println!("cargo:rerun-if-env-changed=LUAU_INCLUDE_DIRS");
    if let Ok(flags) = env::var("LUAU_CXXFLAGS") {
        for flag in flags.split_whitespace() {
            build.flag(flag);
        }
    }
    if let Ok(dirs) = env::var("LUAU_INCLUDE_DIRS") {
        for dir in env::split_paths(&dirs) {
            build.include(dir);
        }
    }
    for name in ["Common", "Ast", "Config", "Compiler", "VM", "Bytecode"] {
        let include = luau.join(name).join("include");
        println!("cargo:rerun-if-changed={}", include.display());
        build.include(include);
    }
    let analysis_src = analysis.join("src");
    let analysis_headers = analysis.join("include/Luau");
    println!("cargo:rerun-if-changed={}", analysis.display());
    println!("cargo:rerun-if-changed={}", analysis_src.display());
    println!("cargo:rerun-if-changed={}", analysis_headers.display());
    println!("cargo:rerun-if-changed=src/bridge.cpp");
    let mut sources: Vec<_> = analysis_src
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "cpp"))
        .collect();
    sources.sort();
    for source in &sources {
        println!("cargo:rerun-if-changed={}", source.display());
    }
    build
        .files(sources)
        .file("src/bridge.cpp")
        .compile("luau_analysis");
}
