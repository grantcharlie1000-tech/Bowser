use super::*;
use wire::ProfileCommand;

impl Browser {
    pub(super) fn profile_command(self: &Rc<Self>, view: &WebView, action: ProfileCommand) {
        if let ProfileCommand::Delete(id) = action {
            let prompt = gtk::MessageDialog::builder()
                .modal(true)
                .transient_for(&self.window)
                .text("Delete this profile and all its browsing data?")
                .secondary_text(&id)
                .build();
            prompt.add_button("Cancel", gtk::ResponseType::Cancel);
            prompt.add_button("Delete profile", gtk::ResponseType::Accept);
            prompt.set_default_response(gtk::ResponseType::Cancel);
            prompt.connect_response(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                view,
                move |dialog, res| {
                    dialog.close();
                    if res == gtk::ResponseType::Accept && w.showing(&view) {
                        w.answer(&view, w.profile_action(ProfileCommand::Delete(id.clone())));
                    }
                }
            ));
            prompt.present();
            return;
        }
        self.answer(view, self.profile_action(action))
    }

    fn refresh_profile(&self, id: &str) {
        if self.shared.profile.is_listed_as(id) {
            for window in self.shared.windows.borrow().iter() {
                window.update(window.active(), false);
            }
        }
    }

    fn profile_action(&self, action: ProfileCommand) -> Result<(), String> {
        let root = profile::app_data_dir().ok_or("No profile folder.")?;
        let get =
            |id: &str| profile::Profile::for_listed_name(&root, id).map_err(|e| e.to_string());
        let launched = match action {
            ProfileCommand::Open(id) => profile::spawn_window(&get(&id)?),
            ProfileCommand::Guest => profile::spawn_guest_window(),
            ProfileCommand::New(name) => {
                let p =
                    profile::create_with_display_name(&root, &name).map_err(|e| e.to_string())?;
                profile::spawn_window(&p)
            }
            ProfileCommand::Rename { id, name } => {
                profile::set_display_name(&root, &id, &name).map_err(|e| e.to_string())?;
                self.refresh_profile(&id);
                return shortcut(&get(&id)?, Shortcut::Refresh);
            }
            ProfileCommand::Look { id, avatar, accent } => {
                profile::set_look(&root, &id, Some(&avatar), Some(&accent))
                    .map_err(|e| e.to_string())?;
                self.refresh_profile(&id);
                return Ok(());
            }
            ProfileCommand::Shortcut(id) => return shortcut(&get(&id)?, Shortcut::Create),
            ProfileCommand::Delete(id) => {
                let p = get(&id)?;
                if !p.root().symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return Err("Profile not found.".into());
                }
                let lock = std::fs::File::open(p.root()).map_err(|e| e.to_string())?;
                fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "Close this profile first.")?;
                profile::delete(&root, &id, &self.shared.profile).map_err(|e| e.to_string())?;
                return shortcut(&p, Shortcut::Remove);
            }
        };
        launched
            .then_some(())
            .ok_or_else(|| "Cannot open that window.".into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    Create,
    Refresh,
    Remove,
}

fn shortcut(p: &Profile, action: Shortcut) -> Result<(), String> {
    let menu = glib::user_data_dir().join("applications");
    let desktop = glib::user_special_dir(glib::UserDirectory::Desktop).filter(|d| d.is_dir());
    if let Some(dir) = desktop.as_deref() {
        shortcut_in(p, action, dir)?;
        if action == Shortcut::Create || dir == menu {
            return Ok(());
        }
    }
    shortcut_in(p, action, &menu)
}

fn shortcut_in(p: &Profile, action: Shortcut, dir: &Path) -> Result<(), String> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let id = p.listed_id().ok_or("A guest cannot have a shortcut.")?;
    let root = std::path::absolute(p.root()).map_err(|e| e.to_string())?;
    let hash = glib::compute_checksum_for_data(
        glib::ChecksumType::Sha256,
        root.as_os_str().as_encoded_bytes(),
    )
    .ok_or("Cannot name the shortcut.")?;
    let path = dir.join(format!("bowser-{}.desktop", &hash[..16]));
    let marker = format!("X-Bowser-Profile={hash}");
    match path.symlink_metadata() {
        Ok(meta) => {
            let ours = meta.is_file()
                && meta.len() <= 65_536
                && fs::read_to_string(&path).is_ok_and(|entry| entry.lines().any(|s| s == marker));
            if !ours {
                return if action == Shortcut::Create {
                    Err("Another file already uses this shortcut name.".into())
                } else {
                    Ok(())
                };
            }
            if action == Shortcut::Remove {
                return fs::remove_file(&path).map_err(|e| e.to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if action != Shortcut::Create {
                return Ok(());
            }
        }
        Err(e) => return Err(e.to_string()),
    }
    let exe = crate::linux::updates::launcher().map_err(|e| e.to_string())?;
    let arg = |value: &str| -> Result<String, String> {
        if value.chars().any(char::is_control) {
            return Err("Invalid shortcut path.".into());
        }
        let quoted = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`")
            .replace('%', "%%");
        Ok(format!("\"{}\"", quoted.replace('\\', "\\\\")))
    };
    let mut exec = arg(exe.to_str().ok_or("Invalid executable path.")?)?;
    if let Some(root) = profile::data_root_override() {
        let root = std::path::absolute(root).map_err(|e| e.to_string())?;
        exec.push_str(&format!(
            " --data-dir {}",
            arg(root.to_str().ok_or("Invalid profile folder.")?)?
        ));
    }
    let name = p.display_name().replace('\\', "\\\\");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Bowser – {name}\nExec={exec} --profile {} --new-window\nIcon=bowser\nTerminal=false\n{marker}\n",
        arg(id)?
    );
    productivity::atomic_write(&path, entry.as_bytes())
        .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o700)))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn profile_shortcuts_follow_the_stable_id_and_only_manage_their_own_files() {
        let dir = std::env::temp_dir().join(format!("bowser-launcher-{}", session::new_slot_id()));
        fs::create_dir(&dir).unwrap();
        let menu = dir.join("applications");
        let work = Profile::named(&dir, "work").unwrap();
        let dev = Profile::named(&dir.join("dev"), "work").unwrap();
        fs::create_dir_all(work.root()).unwrap();
        shortcut_in(&work, Shortcut::Refresh, &menu).unwrap();
        assert!(!menu.exists());
        shortcut_in(&work, Shortcut::Create, &menu).unwrap();
        let path = fs::read_dir(&menu).unwrap().next().unwrap().unwrap().path();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let app = gio::DesktopAppInfo::from_filename(&path).unwrap();
        assert_eq!(app.name(), "Bowser – work");
        profile::set_display_name(&dir, "work", "Web design").unwrap();
        shortcut_in(&work, Shortcut::Refresh, &menu).unwrap();
        assert_eq!(
            gio::DesktopAppInfo::from_filename(&path).unwrap().name(),
            "Bowser – Web design"
        );
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("--profile \"work\" --new-window")
        );
        shortcut_in(&dev, Shortcut::Create, &menu).unwrap();
        assert_eq!(fs::read_dir(&menu).unwrap().count(), 2);
        shortcut_in(&work, Shortcut::Remove, &menu).unwrap();
        assert!(!path.exists());
        fs::write(&path, "my file").unwrap();
        assert!(shortcut_in(&work, Shortcut::Create, &menu).is_err());
        shortcut_in(&work, Shortcut::Refresh, &menu).unwrap();
        shortcut_in(&work, Shortcut::Remove, &menu).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "my file");
        fs::remove_file(&path).unwrap();
        symlink(work.metadata_file(), &path).unwrap();
        assert!(shortcut_in(&work, Shortcut::Create, &menu).is_err());
        shortcut_in(&work, Shortcut::Remove, &menu).unwrap();
        assert!(path.is_symlink());
        fs::remove_dir_all(dir).unwrap();
    }
}
