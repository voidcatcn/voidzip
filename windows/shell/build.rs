fn main() {
    let def = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("voidzip_shell.def");
    println!("cargo:rerun-if-changed={}", def.display());
    println!("cargo:rustc-link-arg-cdylib=/DEF:{}", def.display());
}
