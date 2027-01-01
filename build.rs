fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Analyseur d'espace disque");
        res.set("FileDescription", "Analyseur d'espace disque");
        res.compile().expect("compilation de l'icône Windows");
    }
}
