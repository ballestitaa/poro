// Incrusta el icono de Poro (assets/poro.res) en los ejecutables de este paquete.
// El archivo .res se genera con assets/generar_iconos.py y se versiona.
fn main() {
    let res = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/poro.res");
    println!("cargo:rerun-if-changed={}", res.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    }
}
