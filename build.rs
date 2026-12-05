fn main() {
    println!("cargo:rerun-if-changed=src/apple_thumbnail.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/apple_thumbnail.m")
            .flag("-fobjc-arc")
            .compile("apple_thumbnail");
        for framework in ["Foundation", "ImageIO", "CoreGraphics"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
