fn main() {
    println!("cargo:rerun-if-changed=assets/FabricMirror.rc");
    for icon in [
        "assets/FabricMirror.ico",
        "assets/AppleLight.ico",
        "assets/AppleDark.ico",
        "assets/SettingsLight.ico",
        "assets/SettingsDark.ico",
    ] {
        println!("cargo:rerun-if-changed={icon}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let with_icons = [
        "assets/FabricMirror.ico",
        "assets/AppleLight.ico",
        "assets/AppleDark.ico",
        "assets/SettingsLight.ico",
        "assets/SettingsDark.ico",
    ]
    .iter()
    .all(|path| std::path::Path::new(path).is_file());

    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let resource;
    let status = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        resource = out.join("FabricMirror.res");
        let sdk = std::env::var_os("ProgramFiles(x86)")
            .map(std::path::PathBuf::from)
            .map(|path| path.join("Windows Kits/10/bin"));
        let rc = sdk.and_then(|sdk| {
            let arch = match std::env::consts::ARCH { "aarch64" => "arm64", "x86" => "x86", _ => "x64" };
            std::fs::read_dir(sdk).ok()?.flatten().map(|item| item.path().join(arch).join("rc.exe"))
                .filter(|path| path.is_file()).max()
        }).unwrap_or_else(|| "rc.exe".into());
        let mut cmd = std::process::Command::new(rc);
        cmd.arg("/nologo");
        if with_icons {
            cmd.arg("/dWITH_APP_ICONS");
        }
        cmd.arg("/fo").arg(&resource).arg("assets/FabricMirror.rc").status()
    } else {
        resource = out.join("FabricMirror.o");
        let mut cmd = std::process::Command::new("windres");
        if with_icons {
            cmd.arg("-DWITH_APP_ICONS");
        }
        cmd.args(["assets/FabricMirror.rc", "-O", "coff", "-o"]).arg(&resource).status()
    };
    assert!(status.expect("Windows resource compiler is required to embed app version information").success());
    println!("cargo:rustc-link-arg-bin=FabricMirror={}", resource.display());
}
