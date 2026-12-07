use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=yourandy.manifest");
    println!("cargo:rerun-if-changed=assets/yourandy.ico");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let folder = env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{folder}\\yourandy.manifest");
        // The Windows SDK is not needed for this: the linker takes the finished resource file.
        let icon = fs::read(PathBuf::from(&folder).join("assets/yourandy.ico")).unwrap();
        let resource = PathBuf::from(env::var("OUT_DIR").unwrap()).join("yourandy-icon.res");
        fs::write(&resource, icon_resource(&icon)).unwrap();
        println!("cargo:rustc-link-arg={}", resource.display());
    }
}

/// A .res file with the images of an .ico file (as RT_ICON 1, 2, ...) and their group (RT_GROUP_ICON
/// 1), which is the icon that Windows shows for the exe.
fn icon_resource(ico: &[u8]) -> Vec<u8> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
    let long = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap());
    assert!(word(0) == 0 && word(2) == 1, "not an icon file");
    let count = word(4) as usize;

    let mut res = Vec::new();
    let mut add = |kind: u16, name: u16, data: &[u8]| {
        res.extend((data.len() as u32).to_le_bytes());
        // The header: this size, the type and the name as numbers, the version and the flags.
        res.extend(32u32.to_le_bytes());
        for number in [kind, name] {
            res.extend([0xff, 0xff]);
            res.extend(number.to_le_bytes());
        }
        res.extend(0u32.to_le_bytes());
        // Moveable, pure and discardable, for language 0.
        res.extend([0x30, 0x10, 0, 0]);
        res.extend(0u32.to_le_bytes());
        res.extend(0u32.to_le_bytes());
        res.extend(data);
        res.resize(res.len().next_multiple_of(4), 0);
    };
    // Every .res file starts with an empty resource.
    add(0, 0, &[]);

    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes());
    group.extend((count as u16).to_le_bytes());
    for index in 0..count {
        let entry = 6 + 16 * index;
        let (size, offset) = (long(entry + 8) as usize, long(entry + 12) as usize);
        let id = index as u16 + 1;
        add(RT_ICON, id, &ico[offset..offset + size]);
        // The directory entry of a resource ends in its number, not in an offset.
        group.extend(&ico[entry..entry + 12]);
        group.extend(id.to_le_bytes());
    }
    add(RT_GROUP_ICON, 1, &group);
    res
}
