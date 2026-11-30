fn main() {
    slint_build::compile("ui/app.slint").expect("compiling ui/app.slint");
    // The Windows .exe carries Ledgerly's icon, the bank-file icon and version details.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
        let part = |i: usize| version.split('.').nth(i).unwrap_or("0").to_string();
        let macros = [
            format!("VERSION_MAJOR={}", part(0)),
            format!("VERSION_MINOR={}", part(1)),
            format!("VERSION_PATCH={}", part(2)),
            // windres (GNU) hands -D to its preprocessor through a shell, so the quotes must be
            // escaped to survive; Microsoft's rc takes them as they are.
            if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
                format!("VERSION_STRING=\"{version}\"")
            } else {
                format!("VERSION_STRING=\\\"{version}\\\"")
            },
        ];
        embed_resource::compile("assets/windows/ledgerly.rc", &macros).manifest_optional().expect("compiling the Windows resources");
    }
}
