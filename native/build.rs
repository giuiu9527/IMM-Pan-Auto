fn main() {
    let version = include_str!("../VERSION").trim();
    let icon = "../app/ui/assets/app.ico";
    println!("cargo:rerun-if-changed=../VERSION");
    println!("cargo:rerun-if-changed={icon}");
    let number = version.split('.').take(3).enumerate().fold(0, |n, (i, v)| {
        n | (v.parse::<u64>().unwrap() << (48 - i * 16))
    });
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "IMM-Pan-Auto")
        .set("FileVersion", version)
        .set("ProductVersion", version)
        .set_version_info(winresource::VersionInfo::FILEVERSION, number)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, number)
        .compile()
        .unwrap();
}
