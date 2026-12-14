//! Look only for bookmarks in known Linux profile directories. This runs on
//! explicit import, never on startup, and doesn't open any browser database.
use super::BrowserProfile;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn detect_browser_profiles() -> Vec<BrowserProfile> {
    let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return vec![];
    };
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    profiles(&home, &config)
}

fn profiles(home: &Path, config: &Path) -> Vec<BrowserProfile> {
    let mut profiles = Vec::new();
    for (browser, folder) in [
        ("Chrome", "google-chrome"),
        ("Chrome", "chromium"),
        ("Edge", "microsoft-edge"),
        ("Brave", "BraveSoftware/Brave-Browser"),
        ("Opera", "opera"),
        ("Vivaldi", "vivaldi"),
        ("Helium", "net.imput.helium"),
        ("Helium", "helium"),
    ] {
        chromium(&mut profiles, browser, &config.join(folder));
    }
    for (browser, folder) in [
        ("Chrome", "snap/chromium/common/chromium"),
        ("Chrome", ".var/app/org.chromium.Chromium/config/chromium"),
        ("Chrome", ".var/app/com.google.Chrome/config/google-chrome"),
        (
            "Brave",
            ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser",
        ),
        ("Edge", ".var/app/com.microsoft.Edge/config/microsoft-edge"),
        ("Vivaldi", ".var/app/com.vivaldi.Vivaldi/config/vivaldi"),
        ("Opera", ".var/app/com.opera.Opera/config/opera"),
    ] {
        chromium(&mut profiles, browser, &home.join(folder));
    }
    for dir in [
        home.join(".mozilla/firefox"),
        config.join("mozilla/firefox"),
        home.join("snap/firefox/common/.mozilla/firefox"),
        home.join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
    ] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten().take(512) {
            let root = e.path();
            if root.join("bookmarkbackups").is_dir() {
                profiles.push(BrowserProfile {
                    browser: "Firefox",
                    name: e.file_name().to_string_lossy().into_owned(),
                    root,
                    bookmarks: None,
                });
            }
        }
    }
    profiles.sort_by(|a, b| {
        (a.browser, a.name != "Default", &a.name).cmp(&(b.browser, b.name != "Default", &b.name))
    });
    profiles
}

fn chromium(profiles: &mut Vec<BrowserProfile>, browser: &'static str, dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut candidate = |name: String, root: PathBuf| {
        let file = root.join("Bookmarks");
        if file.is_file() {
            profiles.push(BrowserProfile {
                browser,
                name,
                root,
                bookmarks: Some(file),
            });
        }
    };
    candidate("Default".into(), dir.to_owned());
    for e in entries.flatten().take(512) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "Default" || name.starts_with("Profile ") {
            candidate(name, e.path())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_xdg_snap_and_flatpak_profiles_and_prefers_default() {
        let home = std::env::temp_dir().join(format!(
            "bowser-import-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&home).unwrap();
        for profile in [
            "config/BraveSoftware/Brave-Browser/Profile 2",
            "config/BraveSoftware/Brave-Browser/Default",
            "snap/chromium/common/chromium/Default",
        ] {
            fs::create_dir_all(home.join(profile)).unwrap();
            fs::write(home.join(profile).join("Bookmarks"), b"{}").unwrap();
        }
        fs::create_dir_all(
            home.join(".var/app/org.mozilla.firefox/.mozilla/firefox/example")
                .join("bookmarkbackups"),
        )
        .unwrap();
        let found = profiles(&home, &home.join("config"));
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(
            found
                .iter()
                .map(|p| (p.browser, p.name.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Brave", "Default"),
                ("Brave", "Profile 2"),
                ("Chrome", "Default"),
                ("Firefox", "example")
            ]
        );
    }
}
