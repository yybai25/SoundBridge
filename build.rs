use std::{collections::BTreeMap, env, fs, io, path::PathBuf};

fn resources(lang: &str) -> BTreeMap<String, String> {
    let path = format!("Strings/{lang}/Resources.resw");
    println!("cargo:rerun-if-changed={path}");
    let source = fs::read_to_string(path).expect("read localization resources");
    let xml = roxmltree::Document::parse(&source).expect("parse RESW");
    xml.descendants()
        .filter(|n| n.has_tag_name("data"))
        .map(|n| {
            let key = n.attribute("name").expect("resource name");
            let value = n
                .children()
                .find(|c| c.has_tag_name("value"))
                .and_then(|c| c.text())
                .expect("resource value");
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

fn main() -> io::Result<()> {
    let english = resources("en-US");
    let chinese = resources("zh-CN");
    assert!(
        english.keys().eq(chinese.keys()),
        "localization keys must match"
    );
    let mut table =
        String::from("fn lookup(key: &str, chinese: bool) -> &str { let (en, zh) = match key {\n");
    for (key, value) in english {
        let translated = &chinese[&key];
        table.push_str(&format!("{key:?} => ({value:?}, {translated:?}),\n"));
    }
    table.push_str("_ => return key, }; if chinese { zh } else { en } }");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    fs::write(out.join("strings.rs"), table)?;

    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=Assets");
    windows_reactor_setup::as_self_contained();
    // The linker merges the application's PerMonitorV2 declaration into the SDK manifest.
    let project = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest dir"));
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        project.join("app.manifest").display()
    );
    let mut resource = winresource::WindowsResource::new();
    resource
        .set("ProductName", "SoundBridge")
        .set("FileDescription", "SoundBridge Bluetooth audio receiver")
        .set("OriginalFilename", "SoundBridge.exe")
        .set_icon_with_id("Assets/SoundBridge.ico", "1");
    resource.compile()
}
