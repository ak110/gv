fn main() {
    // unrar_sysのcrypt.cppがadvapi32.libのCryptAcquireContextW等を参照するが自身のbuild.rsでリンクしない。 (pyfltr: allow-comment)
    // 他クレート経由の暗黙リンクに依存せずRAR有効時は明示リンクし、unrar_sys側で対応されたら撤去する。 (pyfltr: allow-comment)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var_os("CARGO_CFG_GV_NO_RAR").is_none()
    {
        println!("cargo:rustc-link-lib=advapi32");
    }

    let mut res = winresource::WindowsResource::new();
    for (id, path) in [
        ("1", "resources/icon1.ico"),
        ("2", "resources/icon2.ico"),
        ("3", "resources/icon3.ico"),
    ] {
        res.set_icon_with_id(path, id);
    }

    let version = env!("CARGO_PKG_VERSION");
    let parts: Vec<u64> = version.split('.').filter_map(|s| s.parse().ok()).collect();
    let major = parts.first().copied().unwrap_or(0);
    let minor = parts.get(1).copied().unwrap_or(0);
    let patch = parts.get(2).copied().unwrap_or(0);
    let ver_u64 = major << 48 | minor << 32 | patch << 16;

    res.set_version_info(winresource::VersionInfo::FILEVERSION, ver_u64);
    res.set_version_info(winresource::VersionInfo::PRODUCTVERSION, ver_u64);
    res.set("FileDescription", "ぐらびゅ");
    res.set("ProductName", "ぐらびゅ");
    res.set("FileVersion", version);
    res.set("ProductVersion", version);
    res.set("LegalCopyright", "MIT License");
    res.set_manifest(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#,
    );

    if let Err(e) = res.compile() {
        panic!(
            "アイコンとバージョン情報を実行ファイルへ埋め込めません: {e}。\
             この出力のRC Errorを確認し、WindowsではWindows SDKのrc.exe、Linuxではllvm-rcを使えるようにしてからビルドし直してください"
        );
    }
}
