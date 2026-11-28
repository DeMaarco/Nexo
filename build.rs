fn main() {
    println!("cargo:rerun-if-changed=nexo.rc");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");
    // Incrusta el icono en el ejecutable; en otros sistemas no hace nada.
    embed_resource::compile("nexo.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
