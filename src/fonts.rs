//! Unicode coverage for non-Latin titles.
//!
//! egui ships Latin/Greek/Cyrillic only, so Japanese, Chinese and Korean titles
//! used to draw as tofu boxes. The fonts below are part of Windows itself, so
//! nothing is bundled: one face per script is registered as a *fallback* after
//! the built-in families, which keeps the Latin look and fills in CJK.

use std::sync::Arc;

/// One preferred face per script, in order. Several are TrueType Collections,
/// hence the face index.
const JAPANESE: [(&str, u32); 3] = [
    (r"C:\Windows\Fonts\YuGothR.ttc", 0),
    (r"C:\Windows\Fonts\meiryo.ttc", 0),
    (r"C:\Windows\Fonts\msgothic.ttc", 0),
];
const CHINESE: [(&str, u32); 2] = [
    (r"C:\Windows\Fonts\msyh.ttc", 0),
    (r"C:\Windows\Fonts\simsunb.ttf", 0),
];
const KOREAN: [(&str, u32); 1] = [(r"C:\Windows\Fonts\malgun.ttf", 0)];

/// Register one CJK font per script as a fallback family.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut added = Vec::new();
    for group in [&JAPANESE[..], &CHINESE[..], &KOREAN[..]] {
        for (path, index) in group {
            if !std::path::Path::new(path).is_file() {
                continue;
            }
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            if bytes.len() < 1024 {
                continue;
            }
            let name = format!("system-cjk-{}", added.len());
            let mut data = egui::FontData::from_owned(bytes);
            data.index = *index;
            fonts.font_data.insert(name.clone(), Arc::new(data));
            added.push(name);
            break;
        }
    }
    if added.is_empty() {
        return;
    }
    for family in [
        egui::FontFamily::Proportional,
        egui::FontFamily::Monospace,
    ] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.extend(added.iter().cloned());
        }
    }
    ctx.set_fonts(fonts);

    {
        use std::io::Write;
        let path = crate::store::root().join("kalak.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "[fonts] loaded {} CJK fallback face(s)", added.len());
        }
    }
}
