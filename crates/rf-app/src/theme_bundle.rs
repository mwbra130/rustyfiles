//! A store bundle is data only. Never extract paths supplied by a general-purpose archive.
use std::{fs, io::Read, path::{Path, PathBuf}};
use anyhow::{ensure, Result};
use serde::Deserialize;
use crate::settings::{self, Settings};

pub(crate) use rf_settings::appearance::Appearance;

fn appearance(folder: &Path) -> Result<Option<Appearance>> {
    #[derive(Deserialize)]
    struct Document { appearance: Option<Appearance> }
    let bytes = fs::read(folder.join("theme.toml"))?;
    let text = crate::themes::toml_text(&bytes).ok_or_else(|| anyhow::anyhow!("invalid theme text"))?;
    let mut doc: Document = toml::from_str(&text)?;
    if let Some(a) = &mut doc.appearance {
        if let Some(image) = &mut a.background_image {
            ensure!(image.as_os_str() == "background.png", "expected background.png");
            *image = folder.join("background.png");
            ensure!(image.is_file(), "missing background.png");
        }
        if let Some(n) = a.background_opacity {
            ensure!((0.05..=0.60).contains(&n), "invalid background opacity");
        }
    }
    Ok(doc.appearance)
}

pub(crate) fn switch(s: &mut Settings, name: String, next: Option<Appearance>) {
    if let Some(old) = s.before_bundle.take() {
        old.apply(s);
    }
    s.before_bundle = next.map(|a| a.apply(s));
    s.theme_folder = name;
}

pub(crate) fn select(name: String, cx: &mut gpui::App) {
    use gpui::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let request = LAST.fetch_add(1, Relaxed) + 1;
    let folder = crate::themes::dir().filter(|_| crate::themes_market::valid_id(&name)).map(|d| d.join(&name));
    cx.spawn(async move |cx| {
        let next = cx.background_spawn(async move {
            folder.and_then(|d| appearance(&d).ok().flatten())
        }).await;
        cx.update(|cx| {
            if LAST.load(Relaxed) == request {
                settings::update(cx, |s| switch(s, name, next));
            }
        });
    }).detach();
}

fn member_limit(name: &str) -> Option<u64> {
    match name {
        "theme.toml" | "LICENSE" | "LICENSE.txt" | "NOTICE.txt" => Some(256 << 10),
        "background.png" => Some(32 << 20),
        "preview.png" => Some(4 << 20),
        "fonts/LICENSE.txt" => Some(256 << 10),
        _ if name.starts_with("fonts/") => {
            let face = name.strip_prefix("fonts/")?;
            let (_, ext) = face.rsplit_once('.')?;
            (rf_core::rename::validate(face).is_ok() && matches!(ext, "ttf" | "otf")).then_some(16 << 20)
        }
        _ => {
            let (stem, ext) = name.strip_prefix("icons/")?.split_once('.')?;
            (crate::themes_market::valid_id(stem) && matches!(ext, "ico" | "png" | "svg")).then_some(2 << 20)
        }
    }
}

pub(crate) fn install(path: &Path, root: &Path, id: &str, cancelled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let target = root.join(id);
    ensure!(!target.try_exists()?, "theme folder already exists");
    let mut zip = rf_archive::ZipArchive::new(std::io::BufReader::new(fs::File::open(path)?))?;
    ensure!(zip.len() <= 1024, "too many entries");
    let stage = root.join(format!(".{id}.{}.install", std::process::id()));
    fs::create_dir(&stage)?;
    let result = (|| -> Result<()> {
        fs::create_dir(stage.join("icons"))?;
        let mut left = 96u64 << 20;
        let mut names = std::collections::HashSet::new();
        for index in 0..zip.len() {
            ensure!(!cancelled(), "cancelled");
            let file = zip.by_index(index)?;
            let name = file.name()?.into_owned();
            ensure!(!file.is_symlink() && file.name_raw() == name.as_bytes(), "invalid entry");
            if matches!(name.as_str(), "icons/" | "fonts/") && file.is_dir() { continue; }
            let limit = member_limit(&name).ok_or_else(|| anyhow::anyhow!("unexpected theme entry: {name}"))?.min(left);
            ensure!(file.is_file() && names.insert(name.to_ascii_lowercase()), "duplicate or invalid entry");
            let size = file.size();
            if name.starts_with("fonts/") && !stage.join("fonts").exists() {
                fs::create_dir(stage.join("fonts"))?;
            }
            // (a licence or notice file may be empty; a picture, a font or theme.toml may not)
            let may_be_empty = matches!(name.as_str(), "LICENSE" | "LICENSE.txt" | "NOTICE.txt" | "fonts/LICENSE.txt");
            ensure!((size > 0 || may_be_empty) && size <= limit, "invalid asset size");
            let mut out = fs::File::create_new(stage.join(&name))?;
            ensure!(std::io::copy(&mut file.take(size + 1), &mut out)? == size, "wrong asset size");
            left -= size;
            drop(out);
            if name.ends_with(".png") {
                let reader = image::ImageReader::open(stage.join(&name))?.with_guessed_format()?;
                ensure!(reader.format() == Some(image::ImageFormat::Png), "invalid PNG");
                let (w,h) = reader.into_dimensions()?;
                ensure!(w <= 8192 && h <= 8192 && u64::from(w)*u64::from(h) <= 36_000_000, "oversized PNG");
                // an icon is decoded whole for every tile that shows it: a large one costs that memory many times over
                ensure!(!name.starts_with("icons/") || (w <= 1024 && h <= 1024), "oversized icon");
            }
        }
        let bytes = fs::read(stage.join("theme.toml"))?;
        let text = crate::themes::toml_text(&bytes).ok_or_else(|| anyhow::anyhow!("invalid theme text"))?;
        let theme = crate::themes::parse(&text).map_err(anyhow::Error::msg)?;
        ensure!(theme.has_overrides(), "the theme changes nothing");
        appearance(&stage)?;
        ensure!(!cancelled(), "cancelled");
        fs::rename(&stage, &target)?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_dir_all(&stage); }
    result.map(|_| target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{BackdropPref, MenuMaterial};
    use crate::themes_market::{install_in, remove_in};

    #[test]
    fn bundle_paths_are_closed() {
        for bad in ["../theme.toml", "icons/../x.png", "icons/a:b.png", "icons/con.ico", "icons/dir/a.svg", "icons/a.exe", "C:/file.ico", "icons/a\\b.ico"] {
            assert!(member_limit(bad).is_none(), "{bad}");
        }
        assert!(member_limit("icons/pdf.ico").is_some());
    }

    #[test]
    fn bundle_install_is_atomic_and_restores_preferences() {
        let root = std::env::temp_dir().join(format!("bundle-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let src = root.join("theme.toml");
        let zip = root.join("sample.zip");
        let pack = |text| {
            fs::write(&src, text).unwrap();
            rf_archive::compress(std::slice::from_ref(&src), &zip, rf_archive::Format::Zip, 1, &mut |_| {}, &|| false).unwrap();
        };
        pack("[dark]\naccent='#abcdef'\n[appearance]\nbackground_image='../x.png'");
        assert!(install(&zip, &root, "sample", &|| false).is_err());
        assert!(!root.join("sample").exists());
        fs::remove_file(&zip).unwrap();
        pack("[dark]\naccent='#abcdef'\n[appearance]\nbackdrop='acrylic'\nmenu_material='glass'");
        let folder = install(&zip, &root, "sample", &|| false).unwrap();
        assert!(install(&zip, &root, "sample", &|| false).is_err());
        let mut s = Settings::default();
        s.background_image = Some("old.png".into());
        s.backdrop = BackdropPref::Solid;
        switch(&mut s, "sample".into(), appearance(&folder).unwrap());
        assert_eq!(s.backdrop, BackdropPref::Acrylic);
        assert_eq!(s.menu_material, MenuMaterial::Glass);
        assert_eq!(s.background_image, None);
        let mut restored: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        switch(&mut restored, "classic".into(), None);
        assert_eq!(restored.background_image, Some("old.png".into()));
        assert_eq!(restored.backdrop, BackdropPref::Solid);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "set RUSTYFILES_THEMES_MANIFEST to a local bundle catalogue"]
    fn local_bundle_catalogue() {
        assert!(Path::new(&std::env::var("RUSTYFILES_THEMES_MANIFEST").unwrap()).is_file());
        let list = crate::themes_market::fetch_list().unwrap();
        assert!(!list.themes.is_empty());
        let root = std::env::temp_dir().join(format!("store-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut s = Settings::default();
        s.background_image = Some("before.png".into());
        for info in &list.themes {
            let folder = install_in(&root, info, &|| false).unwrap();
            let next = appearance(&folder).unwrap().unwrap();
            switch(&mut s, info.id.clone(), Some(next));
            let wall = folder.join("background.png");
            assert_eq!(s.background_image, wall.is_file().then_some(wall));
            let icons = fs::read_dir(folder.join("icons")).unwrap().count();
            assert!(icons > 0);
            assert_eq!(crate::themes::load(&folder, &info.id).name, info.id);
            println!("{}: {icons} icons, image {:?}", info.name, s.background_image);
        }
        switch(&mut s, String::new(), None);
        assert_eq!(s.background_image, Some("before.png".into()));
        for info in list.themes { remove_in(&root, &info.id).unwrap(); }
        fs::remove_dir(root).unwrap();
    }
}
