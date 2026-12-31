//! Pone el ícono y el nombre en el .exe.
fn main() {
    // Sin esto, Windows busca sus propias bibliotecas primero en la carpeta de la app: una falsa en
    // Descargas se cargaría al abrirla. 0x800 es "solo las de System32".
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    println!("cargo:rerun-if-changed=assets/parlanda.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/parlanda.ico")
        .set("ProductName", "Parlanda")
        .set("FileDescription", "Parlanda")
        .compile()
        .expect("agregar el ícono");
}
