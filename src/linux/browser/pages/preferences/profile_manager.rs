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
                return profile::set_display_name(&root, &id, &name)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
            }
            ProfileCommand::Look { id, avatar, accent } => {
                let p = get(&id)?;
                let mut meta = profile::ProfileMetadata::load(&p);
                meta.avatar = avatar;
                meta.accent = accent;
                return meta.save(&p).map_err(|e| e.to_string());
            }
            ProfileCommand::Shortcut(id) => return shortcut(&get(&id)?),
            ProfileCommand::Delete(id) => {
                let p = get(&id)?;
                if !p.root().symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return Err("Profile not found.".into());
                }
                let lock = std::fs::File::open(p.root()).map_err(|e| e.to_string())?;
                fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "Close this profile first.")?;
                return profile::delete(&root, &id, &self.shared.profile)
                    .map_err(|e| e.to_string());
            }
        };
        launched
            .then_some(())
            .ok_or_else(|| "Cannot open that window.".into())
    }
}

fn shortcut(p: &Profile) -> Result<(), String> {
    let id = p.listed_id().ok_or("A guest cannot have a shortcut.")?;
    let dir = glib::user_special_dir(glib::UserDirectory::Desktop)
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| glib::user_data_dir().join("applications"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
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
        exec.push_str(&format!(
            " --data-dir {}",
            arg(root.to_str().ok_or("Invalid profile folder.")?)?
        ));
    }
    let name = p.display_name().replace('\\', "\\\\");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Bowser – {name}\nExec={exec} --profile {} --new-window\nIcon=bowser\nTerminal=false\n",
        arg(id)?
    );
    let hash = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, id.as_bytes())
        .ok_or("Cannot name the shortcut.")?;
    let path = dir.join(format!("bowser-{}.desktop", &hash[..16]));
    use std::os::unix::fs::PermissionsExt;
    productivity::atomic_write(&path, entry.as_bytes())
        .and_then(|()| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| e.to_string())
}
