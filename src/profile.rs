//! Per-profile data locations: the single place that decides where Bowser keeps its files.
//!
//! The default profile uses `%LOCALAPPDATA%\Bowser` exactly as before. A named profile
//! (`--profile <name>`) lives in `%LOCALAPPDATA%\Bowser\Profiles\<name>\` and owns its own
//! WebView2 user-data folder, session, tab groups, settings, blocker sites and password vault,
//! so profiles share no browser data. The app-wide updater files stay under `%LOCALAPPDATA%\Bowser`.
//!
//! A profile's folder name is its stable id (`--profile <id>`, desktop shortcuts, the taskbar
//! group). What people see is its display name, kept in `profile.txt` as `name=`; it may use any
//! letters and spaces and can be changed at any time, even while the profile is open.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub const DEFAULT_NAME: &str = "default";
pub const PROFILES_DIR_NAME: &str = "Profiles";
pub const MAX_NAME_LEN: usize = 32;
/// Longest display name, in characters.
pub const MAX_DISPLAY_NAME_CHARS: usize = 32;
/// Upper bound for auto-named profiles (`Profile-1` ... `Profile-999`).
const MAX_AUTO_NAME: u32 = 999;

const APP_DIR_NAME: &str = "Bowser";
const WEBVIEW2_DIR_NAME: &str = "WebView2";
const PASSWORDS_FILE_NAME: &str = "Passwords.dat";
const SEARCH_PROVIDER_FILE_NAME: &str = "search-provider.txt";
const TAB_GROUPS_FILE_NAME: &str = "tab-groups.txt";
const EXTENSIONS_DIR_NAME: &str = "Extensions";
const EXTENSIONS_FILE_NAME: &str = "extensions.txt";
const SETTINGS_FILE_NAME: &str = "settings.txt";
const METADATA_FILE_NAME: &str = "profile.txt";
const LAST_PROFILE_FILE_NAME: &str = "last-profile.txt";
const IMPORT_OFFER_FILE_NAME: &str = "import-offer.txt";
const GUEST_DIR_NAME: &str = "Guest";
const LOCK_FILE_NAME: &str = "running.lock";
const TRASH_PREFIX: &str = ".trash-";
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Windows device names. Names are ASCII alphanumerics, `_` and `-` only, so these exact
/// matches cover every device name that could otherwise be reached through a profile name.
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

static ACTIVE: OnceLock<Profile> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    InvalidName,
    ReservedName,
    NoLocalAppData,
    AlreadyExists,
    /// Another profile already shows that display name.
    NameTaken,
    InvalidDisplayName,
    InvalidMetadata,
    NotFound,
    /// The profile is the running one, or another Bowser window still has it open.
    InUse,
    /// The target resolves outside the Profiles folder, or the Profiles folder is a link.
    OutsideProfiles,
    Io,
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::InvalidName => "Profile names use 1 to 32 letters, digits, '-' or '_'.",
            Self::ReservedName => "That profile name is reserved.",
            Self::NoLocalAppData => "Bowser could not find this user's LocalAppData directory.",
            Self::AlreadyExists => "A profile with that name already exists.",
            Self::NameTaken => "Another profile already uses that name.",
            Self::InvalidDisplayName => "Profile names use 1 to 32 characters.",
            Self::InvalidMetadata => "That profile avatar or accent is not supported.",
            Self::NotFound => "That profile does not exist.",
            Self::InUse => "That profile is open in a Bowser window. Close it first.",
            Self::OutsideProfiles => {
                "Bowser refused to touch a folder outside its Profiles folder."
            }
            Self::Io => "The profile folder could not be changed.",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ProfileError {}

/// A profile and the directory that holds its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    name: Option<String>,
    root: PathBuf,
    guest: bool,
}

/// Lifetime guard that keeps a guest marked live and removes its directory on every exit path.
pub struct GuestSession {
    profile: Profile,
    lock: Option<std::fs::File>,
}

impl GuestSession {
    pub fn start(profile: &Profile) -> Result<Self, ProfileError> {
        if !profile.is_guest() {
            return Err(ProfileError::Io);
        }
        let lock = profile.lock_guest()?;
        Ok(Self {
            profile: profile.clone(),
            lock: Some(lock),
        })
    }
}

impl Drop for GuestSession {
    fn drop(&mut self) {
        self.lock.take();
        let _ = cleanup_guest(&self.profile);
    }
}

/// User-editable presentation details. Unknown keys survive load/save for forward compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMetadata {
    /// The display name chosen for the profile; `None` shows the folder name (or "Default").
    pub name: Option<String>,
    pub avatar: String,
    pub accent: String,
    pub unknown: BTreeMap<String, String>,
}

pub const AVATARS: &[&str] = &["initial", "leaf", "star", "wave", "moon"];
pub const ACCENTS: &[&str] = &["blue", "violet", "teal", "amber", "rose"];

impl Default for ProfileMetadata {
    fn default() -> Self {
        Self {
            name: None,
            avatar: "initial".into(),
            accent: "blue".into(),
            unknown: BTreeMap::new(),
        }
    }
}

/// Checks a display name and returns it trimmed: 1 to 32 characters, no control characters and no
/// invisible direction or zero-width characters (a name is shown in titles and file names).
pub fn validate_display_name(name: &str) -> Result<String, ProfileError> {
    let name = name.trim();
    let count = name.chars().count();
    if count == 0
        || count > MAX_DISPLAY_NAME_CHARS
        || name.chars().any(|c| c.is_control() || crate::downloads::is_hidden_format_char(c))
    {
        return Err(ProfileError::InvalidDisplayName);
    }
    Ok(name.to_owned())
}

/// The label shown for a listed profile id when it has no display name of its own.
pub fn fallback_display_name(listed_name: &str) -> &str {
    if listed_name.eq_ignore_ascii_case(DEFAULT_NAME) {
        "Default"
    } else {
        listed_name
    }
}

impl ProfileMetadata {
    pub fn accent_colour(&self) -> crate::theme::Rgba {
        match self.accent.as_str() {
            "violet" => crate::theme::Rgba::hex(0x6542A5, 255),
            "teal" => crate::theme::Rgba::hex(0x176D62, 255),
            "amber" => crate::theme::Rgba::hex(0x945700, 255),
            "rose" => crate::theme::Rgba::hex(0xA33F5A, 255),
            _ => crate::theme::Rgba::hex(0x2B5FA8, 255),
        }
    }

    /// The chosen display name, else the label for the listed id ("Default" or the folder name).
    pub fn display_name(&self, listed_name: &str) -> String {
        self.name.clone().unwrap_or_else(|| fallback_display_name(listed_name).to_owned())
    }

    pub fn avatar_glyph(&self, name: &str) -> String {
        match self.avatar.as_str() {
            "leaf" => "❧".to_owned(),
            "star" => "✦".to_owned(),
            "wave" => "≈".to_owned(),
            "moon" => "☾".to_owned(),
            _ => name
                .chars()
                .next()
                .map_or_else(|| "B".to_owned(), |c| c.to_uppercase().to_string()),
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut metadata = Self::default();
        for line in text.lines().take(128) {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() || key.len() > 64 || value.len() > 256 {
                continue;
            }
            match key {
                "name" => metadata.name = validate_display_name(value).ok(),
                "avatar" if AVATARS.contains(&value) => metadata.avatar = value.to_owned(),
                "accent" if ACCENTS.contains(&value) => metadata.accent = value.to_owned(),
                "avatar" | "accent" => {}
                _ => {
                    metadata.unknown.insert(key.to_owned(), value.to_owned());
                }
            }
        }
        metadata
    }

    pub fn load(profile: &Profile) -> Self {
        fs::read_to_string(profile.metadata_file())
            .map_or_else(|_| Self::default(), |text| Self::parse(&text))
    }

    pub fn save(&self, profile: &Profile) -> Result<(), ProfileError> {
        if !AVATARS.contains(&self.avatar.as_str()) || !ACCENTS.contains(&self.accent.as_str()) {
            return Err(ProfileError::InvalidMetadata);
        }
        let mut text = String::new();
        if let Some(name) = &self.name {
            text.push_str("name=");
            text.push_str(&validate_display_name(name)?);
            text.push('\n');
        }
        text.push_str(&format!("avatar={}\naccent={}\n", self.avatar, self.accent));
        for (key, value) in &self.unknown {
            if !key.is_empty()
                && key.len() <= 64
                && !key.contains(['=', '\r', '\n'])
                && value.len() <= 256
                && !value.contains(['\r', '\n'])
                && key != "name"
                && key != "avatar"
                && key != "accent"
            {
                text.push_str(key);
                text.push('=');
                text.push_str(value);
                text.push('\n');
            }
        }
        fs::write(profile.metadata_file(), text).map_err(|_| ProfileError::Io)
    }
}

impl Profile {
    /// The default profile, rooted at `%LOCALAPPDATA%\Bowser` (`app_data`).
    pub fn default_in(app_data: &Path) -> Self {
        Self {
            name: None,
            root: app_data.to_path_buf(),
            guest: false,
        }
    }

    /// A named profile under `<app_data>\Profiles\<name>`. Validates the name; does not create it.
    pub fn named(app_data: &Path, name: &str) -> Result<Self, ProfileError> {
        validate_name(name)?;
        #[cfg(target_os = "linux")]
        let existing = list(app_data).into_iter().find(|id| id.eq_ignore_ascii_case(name));
        #[cfg(target_os = "linux")]
        let name = existing.as_deref().unwrap_or(name);
        Ok(Self {
            name: Some(name.to_owned()),
            root: profiles_dir(app_data).join(name),
            guest: false,
        })
    }

    /// Creates a fresh guest directory under the per-user LocalAppData tree. Windows applies the
    /// parent ACL on creation; guest data never goes into a shared system temporary directory.
    pub fn guest_in(app_data: &Path) -> Result<Self, ProfileError> {
        let guests = app_data.join(GUEST_DIR_NAME);
        fs::create_dir_all(&guests).map_err(|_| ProfileError::Io)?;
        if !is_plain_dir(&guests) {
            return Err(ProfileError::OutsideProfiles);
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for attempt in 0..8u8 {
            let root = guests.join(format!("{}-{nonce}-{attempt}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => {
                    return Ok(Self {
                        name: None,
                        root,
                        guest: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(ProfileError::Io),
            }
        }
        Err(ProfileError::Io)
    }

    /// Holds an exclusive marker for the lifetime of a guest window.
    pub fn lock_guest(&self) -> Result<std::fs::File, ProfileError> {
        if !self.is_guest() {
            return Err(ProfileError::Io);
        }
        crate::session::open_marker(OpenOptions::new().write(true).create(true).truncate(false), &self.root.join(LOCK_FILE_NAME))
            .map_err(|_| ProfileError::Io)
    }

    /// The profile for a listed name: `DEFAULT_NAME` maps to the default profile.
    pub fn for_listed_name(app_data: &Path, name: &str) -> Result<Self, ProfileError> {
        validate_listed_name(name)?;
        if name == DEFAULT_NAME {
            Ok(Self::default_in(app_data))
        } else {
            Self::named(app_data, name)
        }
    }

    /// `None` for the default profile.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Per-profile local productivity files. These remain plain text so users can back them up
    /// or edit them directly; they are separate for every named profile.
    pub fn notes_file(&self) -> PathBuf {
        self.root.join("notes.txt")
    }
    pub fn tasks_file(&self) -> PathBuf {
        self.root.join("tasks.txt")
    }
    pub fn saved_sessions_file(&self) -> PathBuf {
        self.root.join("sessions.txt")
    }
    /// Local history (`unix_ts<TAB>url<TAB>title`) and bookmarks (`title<TAB>url<TAB>folder`),
    /// one UTF-8 entry per line; the importer writes the same formats.
    pub fn history_file(&self) -> PathBuf {
        self.root.join("history.txt")
    }
    /// Downloads list (`downloads.txt`, see `crate::downloads`).
    pub fn downloads_file(&self) -> PathBuf {
        self.root.join("downloads.txt")
    }
    pub fn bookmarks_file(&self) -> PathBuf {
        self.root.join("bookmarks.txt")
    }
    pub fn bookmarks_v2_file(&self) -> PathBuf {
        self.root.join("bookmarks-v2.txt")
    }
    pub fn sidebar_file(&self) -> PathBuf {
        self.root.join("sidebar.txt")
    }
    pub fn favicons_dir(&self) -> PathBuf {
        self.root.join("favicons")
    }

    /// Whether the first-run migration offer has not been answered for this profile.
    pub fn import_offer_pending(&self) -> bool {
        !self.is_guest() && !self.root.join(IMPORT_OFFER_FILE_NAME).exists()
    }

    /// Stores any first-run offer choice inside this profile. The marker contains no user data.
    pub fn remember_import_offer_choice(&self) -> io::Result<()> {
        if self.is_guest() { return Ok(()); }
        fs::write(self.root.join(IMPORT_OFFER_FILE_NAME), "answered\n")
    }
    pub fn history_enabled_file(&self) -> PathBuf {
        self.root.join("history-enabled.txt")
    }

    /// History is opt-out; absent or malformed preference keeps the default enabled. Read from disk
    /// once per process and profile (this runs on every navigation); [`Self::set_history_enabled`]
    /// is the only writer and drops the remembered value.
    pub fn history_enabled(&self) -> bool {
        let file = self.history_enabled_file();
        let mut cache = HISTORY_ENABLED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, enabled)) = cache.iter().find(|(path, _)| *path == file) {
            return *enabled;
        }
        let enabled = fs::read_to_string(&file)
            .ok()
            .is_none_or(|value| value.trim() != "0");
        if cache.len() >= HISTORY_ENABLED_FILES {
            cache.remove(0);
        }
        cache.push((file, enabled));
        enabled
    }

    pub fn set_history_enabled(&self, enabled: bool) -> io::Result<()> {
        let file = self.history_enabled_file();
        let written = fs::write(&file, if enabled { "1\n" } else { "0\n" });
        // Whatever the write did, the file is now the truth: the next read looks at it again.
        HISTORY_ENABLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(path, _)| *path != file);
        written
    }

    pub fn is_default(&self) -> bool {
        self.name.is_none() && !self.guest
    }

    pub fn is_guest(&self) -> bool {
        self.guest
    }

    /// The listed name: `default` or the profile name.
    pub fn listed_name(&self) -> &str {
        self.name
            .as_deref()
            .unwrap_or(if self.guest { "Guest" } else { DEFAULT_NAME })
    }

    /// The listed id (`default` or the folder name); `None` for a guest window, whose folder is
    /// not a listed profile (and "Guest" can be a real profile's folder name).
    pub fn listed_id(&self) -> Option<&str> {
        (!self.guest).then(|| self.listed_name())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// WebView2 user-data folder (cookies, storage, cache). Never shared between profiles.
    pub fn webview2_dir(&self) -> PathBuf {
        self.root.join(WEBVIEW2_DIR_NAME)
    }

    /// Isolated cookies and site data for pinned web apps in this profile.
    pub fn web_apps_dir(&self) -> PathBuf {
        self.root.join("WebApps")
    }

    /// Crash-recovery session files and the running marker.
    pub fn session_dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// Directory holding `blocker-sites.txt` and the optional `shield.srl` (the user's Bowser
    /// Shield rules, at most 256 KiB, read at startup).
    pub fn blocker_dir(&self) -> PathBuf {
        self.root.clone()
    }

    pub fn settings_file(&self) -> PathBuf {
        self.root.join(SETTINGS_FILE_NAME)
    }

    /// Shortcut assignments and the keyboard / Quick Commands options (`crate::commands::store`).
    pub fn keybindings_file(&self) -> PathBuf {
        self.root.join("keybindings.txt")
    }

    /// Command chains (`crate::commands::chains`).
    pub fn chains_file(&self) -> PathBuf {
        self.root.join("chains.txt")
    }

    pub fn metadata_file(&self) -> PathBuf {
        self.root.join(METADATA_FILE_NAME)
    }

    pub fn tab_groups_file(&self) -> PathBuf {
        self.root.join(TAB_GROUPS_FILE_NAME)
    }

    /// Per-profile workspace membership and active workspace.
    pub fn workspaces_file(&self) -> PathBuf {
        self.root.join(crate::workspaces::FILE_NAME)
    }

    pub fn search_provider_file(&self) -> PathBuf {
        self.root.join(SEARCH_PROVIDER_FILE_NAME)
    }

    pub fn passwords_file(&self) -> PathBuf {
        self.root.join(PASSWORDS_FILE_NAME)
    }

    /// Saved addresses and payment cards for form autofill, DPAPI-protected like the passwords.
    #[cfg(windows)]
    pub fn autofill_file(&self) -> PathBuf {
        self.root.join(crate::autofill::FILE_NAME)
    }

    /// Host-only request counters for the Privacy dashboard.
    pub fn privacy_stats_file(&self) -> PathBuf {
        self.root.join(crate::privacy_stats::FILE_NAME)
    }

    /// Per-site camera, microphone, location and notification decisions.
    pub fn permissions_file(&self) -> PathBuf {
        self.root.join(crate::permissions::FILE_NAME)
    }

    /// Per-site preferences (page zoom), keyed by origin.
    pub fn site_prefs_file(&self) -> PathBuf {
        self.root.join(crate::site_prefs::FILE_NAME)
    }

    /// Copies of unpacked browser extensions installed into this profile, one folder per id.
    pub fn extensions_dir(&self) -> PathBuf {
        self.root.join(EXTENSIONS_DIR_NAME)
    }

    /// The installed-extension list (`id`, enabled flag, name, version), one line each.
    pub fn extensions_file(&self) -> PathBuf {
        self.root.join(EXTENSIONS_FILE_NAME)
    }

    /// The name people see: the chosen display name, else the folder name ("Default", "Guest").
    pub fn display_name(&self) -> String {
        if self.guest {
            return "Guest".to_owned();
        }
        ProfileMetadata::load(self).display_name(self.listed_name())
    }

    /// Whether this is the listed profile `id` (never true for a guest window).
    pub fn is_listed_as(&self, id: &str) -> bool {
        self.listed_id().is_some_and(|own| own.eq_ignore_ascii_case(id))
    }

    /// Suffix for the window title. Empty for the default profile until it is given a name of
    /// its own, so a one-profile setup keeps its plain title. The title is set on every page
    /// title change, so the answer is kept until `profile.txt` changes on disk; another window of
    /// the profile (another process) renaming it is seen too.
    pub fn title_suffix(&self) -> String {
        if self.guest {
            return " [Guest]".to_owned();
        }
        let stamp = fs::metadata(self.metadata_file()).and_then(|meta| meta.modified()).ok();
        let mut cache = TITLE_SUFFIX.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, _, suffix)) = cache.as_ref().filter(|(root, at, _)| *root == self.root && *at == stamp) {
            return suffix.clone();
        }
        let metadata = ProfileMetadata::load(self);
        let suffix = if self.name.is_none() && metadata.name.is_none() {
            String::new()
        } else {
            let name = metadata.display_name(self.listed_name());
            format!(" [{} {name}]", metadata.avatar_glyph(&name))
        };
        *cache = Some((self.root.clone(), stamp, suffix.clone()));
        suffix
    }

    /// The Windows taskbar identity (AppUserModelID) for this profile's windows, so each profile
    /// gets its own taskbar button and its desktop shortcut pins to it. `None` for the default
    /// profile, which keeps the identity Windows derives from the executable.
    pub fn app_user_model_id(&self) -> Option<String> {
        // Another data root (Dev Bowser, `--data-dir`) holds other profiles of the same names:
        // their windows never share a taskbar button with the installed browser's.
        let root = data_root_override().map_or_else(String::new, |root| format!("{:08x}.", root_tag(root)));
        if self.guest {
            return Some(format!("Bowser.{root}Guest"));
        }
        self.name.as_ref().map(|name| format!("Bowser.{root}Profile.{name}"))
    }
}

/// One listed profile as menus and the settings page show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    /// The listed id: `default` or the folder name.
    pub id: String,
    pub display_name: String,
    pub metadata: ProfileMetadata,
}

impl ProfileSummary {
    /// The listed profile `id` with its display name and look (defaults when it cannot be read).
    pub fn load(app_data: &Path, id: String) -> Self {
        let metadata = Profile::for_listed_name(app_data, &id)
            .map(|profile| ProfileMetadata::load(&profile))
            .unwrap_or_default();
        Self { display_name: metadata.display_name(&id), id, metadata }
    }

    pub fn avatar_glyph(&self) -> String {
        self.metadata.avatar_glyph(&self.display_name)
    }
}

/// Every listed profile with its display name and look, in [`list`] order.
pub fn summaries(app_data: &Path) -> Vec<ProfileSummary> {
    list(app_data).into_iter().map(|id| ProfileSummary::load(app_data, id)).collect()
}

/// True when a profile other than `except` already shows `name` (case-insensitively).
fn display_name_taken(profiles: &[ProfileSummary], name: &str, except: Option<&str>) -> bool {
    let wanted = name.to_lowercase();
    profiles.iter().any(|summary| {
        except.is_none_or(|id| !summary.id.eq_ignore_ascii_case(id))
            && summary.display_name.to_lowercase() == wanted
    })
}

/// Loads, changes and saves a listed profile's `profile.txt`.
fn update_metadata(
    app_data: &Path,
    id: &str,
    change: impl FnOnce(&mut ProfileMetadata),
) -> Result<(), ProfileError> {
    let profile = Profile::for_listed_name(app_data, id)?;
    if !is_plain_dir(profile.root()) {
        return Err(ProfileError::NotFound);
    }
    let mut metadata = ProfileMetadata::load(&profile);
    change(&mut metadata);
    metadata.save(&profile)
}

/// Gives a listed profile (open or not, the default included) a new display name. The folder and
/// everything that refers to it by id stay as they are. Returns the trimmed name.
pub fn set_display_name(app_data: &Path, id: &str, name: &str) -> Result<String, ProfileError> {
    let name = validate_display_name(name)?;
    if display_name_taken(&summaries(app_data), &name, Some(id)) {
        return Err(ProfileError::NameTaken);
    }
    update_metadata(app_data, id, |metadata| metadata.name = Some(name.clone()))?;
    Ok(name)
}

/// Sets a listed profile's avatar and accent (each `None` keeps the current one).
pub fn set_look(
    app_data: &Path,
    id: &str,
    avatar: Option<&str>,
    accent: Option<&str>,
) -> Result<(), ProfileError> {
    update_metadata(app_data, id, |metadata| {
        if let Some(avatar) = avatar {
            metadata.avatar = avatar.to_owned();
        }
        if let Some(accent) = accent {
            metadata.accent = accent.to_owned();
        }
    })
}

/// A folder id derived from a display name: ASCII letters and digits kept, runs of anything else
/// become one `-`. `None` when nothing usable is left (the caller then picks `Profile-N`).
fn folder_id_for(display_name: &str) -> Option<String> {
    let mut id = String::new();
    for c in display_name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id: String = id.chars().take(MAX_NAME_LEN).collect();
    let id = id.trim_end_matches('-').to_owned();
    validate_name(&id).is_ok().then_some(id)
}

/// Creates the first of `ids` whose folder does not exist yet. The create is atomic, and Windows
/// folder names ignore case, so two requests never pick the same folder. `None` when every id is
/// taken or invalid.
fn create_first_free(
    app_data: &Path,
    ids: impl IntoIterator<Item = String>,
) -> Result<Option<Profile>, ProfileError> {
    ensure_profiles_dir(app_data)?;
    for id in ids {
        let Ok(profile) = Profile::named(app_data, &id) else { continue };
        match fs::create_dir(profile.root()) {
            Ok(()) => return Ok(Some(profile)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(ProfileError::Io),
        }
    }
    Ok(None)
}

/// Creates a profile people named: the folder id comes from the name when it can (`Work Stuff`
/// -> `Work-Stuff`, `Work-Stuff-2` when taken), else `Profile-N`. The new profile gets the first
/// accent no other profile uses (blue again once all five are taken).
pub fn create_with_display_name(app_data: &Path, name: &str) -> Result<Profile, ProfileError> {
    let name = validate_display_name(name)?;
    let profiles = summaries(app_data);
    if display_name_taken(&profiles, &name, None) {
        return Err(ProfileError::NameTaken);
    }
    let accent = ACCENTS
        .iter()
        .find(|accent| !profiles.iter().any(|p| p.metadata.accent == **accent))
        .copied()
        .unwrap_or(ACCENTS[profiles.len() % ACCENTS.len()]);
    let named = match folder_id_for(&name) {
        Some(base) => create_first_free(
            app_data,
            (1..=MAX_AUTO_NAME).map(|n| {
                if n == 1 {
                    return base.clone();
                }
                let suffix = format!("-{n}");
                format!("{}{suffix}", &base[..base.len().min(MAX_NAME_LEN - suffix.len())])
            }),
        )?,
        None => None,
    };
    let profile = match named {
        Some(profile) => profile,
        None => create_auto(app_data)?,
    };
    let metadata = ProfileMetadata {
        name: Some(name),
        accent: accent.to_owned(),
        ..ProfileMetadata::default()
    };
    metadata.save(&profile)?;
    Ok(profile)
}

/// A short stable tag for a data root (FNV-1a over its lower-cased path), for taskbar identities.
fn root_tag(root: &Path) -> u32 {
    root.to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

static DATA_ROOT_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// The last window-title suffix worked out, by profile root and `profile.txt` modification time
/// ([`Profile::title_suffix`]).
static TITLE_SUFFIX: Mutex<Option<(PathBuf, Option<SystemTime>, String)>> = Mutex::new(None);

/// The history preference of each profile read so far, by file. A process runs one profile; the
/// bound only keeps tests with many throwaway profiles from growing it.
static HISTORY_ENABLED: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
const HISTORY_ENABLED_FILES: usize = 32;

/// Installs the process-wide app-data root (`--data-dir`, `BOWSER_DATA_DIR`, or a benchmark's
/// throwaway directory). Must be called once, before anything reads or writes persistent state.
/// Creates the directory. Only the first call has an effect.
pub fn set_data_root(path: PathBuf) -> io::Result<()> {
    fs::create_dir_all(&path)?;
    let _ = DATA_ROOT_OVERRIDE.set(path);
    Ok(())
}

/// The explicit app-data root, if this process was given one.
pub fn data_root_override() -> Option<&'static Path> {
    DATA_ROOT_OVERRIDE.get().map(PathBuf::as_path)
}

static DEV_LAUNCH: AtomicBool = AtomicBool::new(false);

/// Marks this process as Dev Bowser. The window title shows it, and the updater stays off.
pub fn set_dev_launch(on: bool) {
    DEV_LAUNCH.store(on, Ordering::Relaxed);
}

/// Suffix that keeps a dev window distinct from the installed browser.
pub fn dev_title_suffix() -> &'static str {
    if DEV_LAUNCH.load(Ordering::Relaxed) {
        " — Dev"
    } else {
        ""
    }
}

/// The regular data directory, ignoring any override. XDG paths must be absolute.
#[cfg(target_os = "linux")]
pub fn real_app_data_dir() -> Option<PathBuf> {
    let absolute = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/share")))
        .map(|dir| dir.join(APP_DIR_NAME))
}

#[cfg(windows)]
pub fn real_app_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|path| path.join(APP_DIR_NAME))
}

/// The one authoritative app-data root: the override when set, else `%LOCALAPPDATA%\Bowser`
/// (`None` when LocalAppData is unset). Every persisted file hangs off this path.
pub fn app_data_dir() -> Option<PathBuf> {
    match data_root_override() {
        Some(path) => Some(path.to_path_buf()),
        #[cfg(not(test))]
        None => real_app_data_dir(),
        // A unit test never reaches the person's real profile: app-flow tests without a
        // `TestProfileGuard` used to save into `%LOCALAPPDATA%\Bowser` (the theme tests left a white
        // background, grey text and high contrast in the default profile's settings.txt, and the
        // typed-history tests their searches). They share one throwaway root per test process instead.
        #[cfg(test)]
        None => Some(unit_test_data_root().to_path_buf()),
    }
}

#[cfg(test)]
fn unit_test_data_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("bowser-unit-tests-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        root
    })
}

/// Records the profile this process runs with. Only the first call has an effect.
pub fn set_active(profile: Profile) {
    let _ = ACTIVE.set(profile);
}

/// The profile this process runs with; the default profile when none was set.
pub fn active() -> Result<Profile, ProfileError> {
    #[cfg(test)]
    if let Some(profile) = TEST_ACTIVE.with(|active| active.borrow().clone()) {
        return Ok(profile);
    }
    if let Some(profile) = ACTIVE.get() {
        return Ok(profile.clone());
    }
    let app_data = app_data_dir().ok_or(ProfileError::NoLocalAppData)?;
    Ok(Profile::default_in(&app_data))
}

// A scoped, thread-local profile for app-flow unit tests. It never redirects another test or
// touches the runner/user's real LOCALAPPDATA profile, unlike process-wide environment overrides.
#[cfg(test)]
thread_local! {
    static TEST_ACTIVE: std::cell::RefCell<Option<Profile>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct TestProfileGuard {
    previous: Option<Profile>,
    root: PathBuf,
    _same_thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(test)]
impl TestProfileGuard {
    pub(crate) fn isolated() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("bowser-app-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&root).expect("create isolated app test profile");
        let previous = TEST_ACTIVE.with(|active| active.replace(Some(Profile::default_in(&root))));
        Self { previous, root, _same_thread: std::marker::PhantomData }
    }
}

#[cfg(test)]
impl Drop for TestProfileGuard {
    fn drop(&mut self) {
        TEST_ACTIVE.with(|active| { active.replace(self.previous.take()); });
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn profiles_dir(app_data: &Path) -> PathBuf {
    app_data.join(PROFILES_DIR_NAME)
}

/// Checks a profile name: 1 to 32 ASCII letters, digits, `-` or `_`, and not a reserved name.
/// Because dots, slashes, colons and spaces are rejected, a valid name is always one plain path
/// component (no `..`, no absolute or drive-relative paths, no trailing dot or space).
pub fn validate_name(name: &str) -> Result<(), ProfileError> {
    let well_formed = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !well_formed {
        return Err(ProfileError::InvalidName);
    }
    if name.eq_ignore_ascii_case(DEFAULT_NAME) {
        return Err(ProfileError::ReservedName);
    }
    if RESERVED_NAMES
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        return Err(ProfileError::InvalidName);
    }
    Ok(())
}

/// Checks a listed id as `--profile` and the settings page take it: exactly `default`, or a
/// valid profile name.
pub fn validate_listed_name(id: &str) -> Result<(), ProfileError> {
    if id == DEFAULT_NAME { Ok(()) } else { validate_name(id) }
}

/// Most profiles a menu or the settings page lists.
pub const MAX_LISTED: usize = 300;

/// The listed profiles: `default` first, then every valid, plain subfolder of `Profiles`
/// sorted case-insensitively. Links, junctions, files and invalid names are skipped.
pub fn list(app_data: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let profiles = profiles_dir(app_data);
    if is_plain_dir(&profiles) {
        if let Ok(entries) = fs::read_dir(&profiles) {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if validate_name(&name).is_ok() && is_plain_dir(&entry.path()) {
                    names.push(name);
                }
            }
        }
    }
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names.insert(0, DEFAULT_NAME.to_owned());
    names
}

/// Creates an empty named profile folder. Fails when the name is taken (case-insensitively).
pub fn create_named(app_data: &Path, name: &str) -> Result<Profile, ProfileError> {
    let profile = Profile::named(app_data, name)?;
    ensure_profiles_dir(app_data)?;
    create_profile_dir(profile.root())?;
    ProfileMetadata::default().save(&profile)?;
    Ok(profile)
}

/// Name for the nth auto-created profile: `Profile-1`, `Profile-2`, ...
pub fn auto_name(n: u32) -> String {
    format!("Profile-{n}")
}

/// Creates the lowest-numbered free `Profile-N` folder. The create is atomic, so two
/// concurrent requests cannot pick the same name.
pub fn create_auto(app_data: &Path) -> Result<Profile, ProfileError> {
    let profile = create_first_free(app_data, (1..=MAX_AUTO_NAME).map(auto_name))?
        .ok_or(ProfileError::AlreadyExists)?;
    ProfileMetadata::default().save(&profile)?;
    Ok(profile)
}

/// Deletes a named profile folder. Refuses the default profile, the running profile, a profile
/// another window has open, and any target that is not a plain folder directly inside `Profiles`.
/// The caller must have obtained the user's confirmation first.
pub fn delete(app_data: &Path, name: &str, current: &Profile) -> Result<(), ProfileError> {
    validate_name(name)?;
    if current
        .name()
        .is_some_and(|running| running.eq_ignore_ascii_case(name))
    {
        return Err(ProfileError::InUse);
    }
    let profiles = profiles_dir(app_data);
    if !is_plain_dir(&profiles) {
        return Err(ProfileError::NotFound);
    }
    let target = profiles.join(name);
    if !is_plain_dir(&target) {
        return Err(ProfileError::NotFound);
    }
    let canonical_profiles = fs::canonicalize(&profiles).map_err(|_| ProfileError::Io)?;
    let canonical_target = fs::canonicalize(&target).map_err(|_| ProfileError::Io)?;
    if canonical_target.parent() != Some(canonical_profiles.as_path()) {
        return Err(ProfileError::OutsideProfiles);
    }
    if is_locked_by_running_session(&target) {
        return Err(ProfileError::InUse);
    }
    // Renaming fails while another process holds files open in the folder, so a profile that
    // is still in use is never half-deleted. The renamed folder is outside the listed names.
    let trash = profiles.join(format!("{TRASH_PREFIX}{name}-{}", std::process::id()));
    fs::rename(&target, &trash).map_err(|_| ProfileError::InUse)?;
    fs::remove_dir_all(&trash).map_err(|_| ProfileError::Io)
}

/// Remembers a profile only after it exists, so invalid or removed names cannot be persisted.
pub fn remember_last_profile(app_data: &Path, name: &str) -> Result<(), ProfileError> {
    fs::create_dir_all(app_data).map_err(|_| ProfileError::Io)?;
    if !is_plain_dir(app_data) {
        return Err(ProfileError::OutsideProfiles);
    }
    if name.eq_ignore_ascii_case(DEFAULT_NAME) {
        return write_last_profile(app_data, &format!("{DEFAULT_NAME}\n"));
    }
    validate_name(name)?;
    let profile = Profile::named(app_data, name)?;
    if !is_plain_dir(profile.root()) {
        return Err(ProfileError::NotFound);
    }
    write_last_profile(app_data, &format!("{name}\n"))
}

/// Writes `last-profile.txt` unless it already holds exactly `text` (every launch remembers).
fn write_last_profile(app_data: &Path, text: &str) -> Result<(), ProfileError> {
    let path = app_data.join(LAST_PROFILE_FILE_NAME);
    if fs::read_to_string(&path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    fs::write(path, text).map_err(|_| ProfileError::Io)
}

/// Explicit flags always win. Persisted selection is limited to normal interactive launches;
/// benchmarks and automation continue using the historical default profile.
pub fn startup_profile(
    app_data: &Path,
    explicit: Option<&str>,
    interactive: bool,
) -> Result<Profile, ProfileError> {
    if let Some(name) = explicit {
        return Profile::for_listed_name(app_data, name);
    }
    if interactive {
        if let Ok(text) = fs::read_to_string(app_data.join(LAST_PROFILE_FILE_NAME)) {
            let name = text.trim();
            if name.eq_ignore_ascii_case(DEFAULT_NAME) {
                return Ok(Profile::default_in(app_data));
            }
            if validate_name(name).is_ok() {
                if let Ok(profile) = Profile::named(app_data, name) {
                    if is_plain_dir(profile.root()) {
                        return Ok(profile);
                    }
                }
            }
        }
    }
    Ok(Profile::default_in(app_data))
}

/// Removes guest directories left by prior crashes. A held session lock marks a live guest.
pub fn sweep_stale_guests(app_data: &Path) -> Result<(), ProfileError> {
    let guests = app_data.join(GUEST_DIR_NAME);
    if !guests.exists() {
        return Ok(());
    }
    if !is_plain_dir(&guests) {
        return Err(ProfileError::OutsideProfiles);
    }
    let mut entries = fs::read_dir(&guests).map_err(|_| ProfileError::Io)?.flatten().peekable();
    // The usual launch: the folder is there but holds no guest, so there is nothing to resolve.
    if entries.peek().is_none() {
        return Ok(());
    }
    let canonical_guests = fs::canonicalize(&guests).map_err(|_| ProfileError::Io)?;
    for entry in entries {
        let path = entry.path();
        if !is_plain_dir(&path) {
            continue;
        }
        let canonical = fs::canonicalize(&path).map_err(|_| ProfileError::Io)?;
        if canonical.parent() != Some(canonical_guests.as_path()) {
            return Err(ProfileError::OutsideProfiles);
        }
        if !is_locked_by_running_session(&path) {
            fs::remove_dir_all(path).map_err(|_| ProfileError::Io)?;
        }
    }
    Ok(())
}

/// Deletes this process's guest directory after its window and WebView2 controller have closed.
pub fn cleanup_guest(profile: &Profile) -> Result<(), ProfileError> {
    if !profile.is_guest() {
        return Ok(());
    }
    let Some(guests) = profile.root().parent() else {
        return Err(ProfileError::OutsideProfiles);
    };
    if !is_plain_dir(guests) || !is_plain_dir(profile.root()) {
        return Err(ProfileError::OutsideProfiles);
    }
    let canonical_guests = fs::canonicalize(guests).map_err(|_| ProfileError::Io)?;
    let canonical_root = fs::canonicalize(profile.root()).map_err(|_| ProfileError::Io)?;
    if canonical_root.parent() != Some(canonical_guests.as_path()) {
        return Err(ProfileError::OutsideProfiles);
    }
    fs::remove_dir_all(profile.root()).map_err(|_| ProfileError::Io)
}

/// Starts a new Bowser process for `profile`. The current window is left open.
pub fn spawn_window(profile: &Profile) -> bool {
    spawn_window_inner(profile, None)
}

/// Starts a new isolated guest window. The new process creates its own unique data directory.
pub fn spawn_guest_window() -> bool {
    launch_command().is_some_and(|mut command| command.arg("--guest").spawn().is_ok())
}

/// This executable, kept in the same app-data root as this process. `None` when the executable
/// cannot be found.
fn launch_command() -> Option<std::process::Command> {
    let mut command = std::process::Command::new(std::env::current_exe().ok()?);
    // Only the window a tab was dragged out to opens at the drop point, never a later one.
    command.env_remove(WINDOW_AT_ENV);
    if let Some(root) = data_root_override() {
        command.arg("--data-dir").arg(root);
    }
    Some(command)
}

/// [`launch_command`] for `profile` (`--profile <id>`, so the default profile is explicit too,
/// whatever `last-profile.txt` says), opening `urls`. `new_window` starts a window of its own even
/// when the profile is open; without it the addresses go to that profile's open window. A guest
/// window's folder cannot be reopened, so a guest gets no `--profile`, as before.
fn profile_command<'a>(
    profile: &Profile,
    new_window: bool,
    urls: impl IntoIterator<Item = &'a url::Url>,
) -> Option<std::process::Command> {
    let mut command = launch_command()?;
    if new_window {
        command.arg("--new-window");
    }
    if let Some(id) = profile.listed_id() {
        command.arg("--profile").arg(id);
    }
    for url in urls {
        command.arg("--open-url").arg(url.as_str());
    }
    Some(command)
}

/// Reopens a further window of `profile` that was left open when Bowser last stopped: a new
/// process that restores the tabs saved in slot `id` (`--restore-window`).
pub fn spawn_restored_window(profile: &Profile, id: &str) -> bool {
    crate::session::valid_slot_id(id)
        && profile_command(profile, true, []).is_some_and(|mut command| command.arg("--restore-window").arg(id).spawn().is_ok())
}

/// Addresses a new window can be given on the command line. The launch parser accepts only
/// these; anything else makes the new process exit before a window exists.
pub fn can_open_in_new_window(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "file")
        && url.username().is_empty()
        && url.password().is_none()
}

/// The environment variable that places a new window: `x,y`, the screen position of its top-left
/// corner (a tab dragged out of a window, `win32::tear_off`).
pub const WINDOW_AT_ENV: &str = "BOWSER_WINDOW_AT";

/// Starts a new Bowser process for `profile` with `url` in its initial tab, its window's top-left
/// corner at screen position `at`.
pub fn spawn_window_with_url_at(profile: &Profile, url: &url::Url, at: (i32, i32)) -> bool {
    can_open_in_new_window(url)
        && profile_command(profile, true, Some(url))
            .is_some_and(|mut command| command.env(WINDOW_AT_ENV, format!("{},{}", at.0, at.1)).spawn().is_ok())
}

/// The position [`WINDOW_AT_ENV`] holds, if it holds a valid one.
pub fn window_at_from_env() -> Option<(i32, i32)> {
    parse_window_at(&std::env::var(WINDOW_AT_ENV).ok()?)
}

fn parse_window_at(text: &str) -> Option<(i32, i32)> {
    let (x, y) = text.split_once(',')?;
    let (x, y) = (x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?);
    // Screen coordinates of any real desktop are far inside this.
    ((-100_000..=100_000).contains(&x) && (-100_000..=100_000).contains(&y)).then_some((x, y))
}

/// Starts a new Bowser process for `profile` and opens `url` in its initial tab.
pub fn spawn_window_with_url(profile: &Profile, url: &url::Url) -> bool {
    if !can_open_in_new_window(url) {
        return false;
    }
    spawn_window_inner(profile, Some(url))
}

/// Opens `url` in `profile`: the launch hands it to that profile's open window as a new tab, or
/// starts a window for the profile when none is open. False when the address cannot be passed on
/// or the process did not start.
pub fn open_url_in(profile: &Profile, url: &url::Url) -> bool {
    !profile.is_guest()
        && can_open_in_new_window(url)
        && profile_command(profile, false, [url]).is_some_and(|mut command| command.spawn().is_ok())
}

/// --- tab stacks (T10) --- "Move the group to a new window": a new Bowser process for `profile`
/// with one tab per address (the first shown, the rest asleep). Addresses a new window cannot take
/// are left out; false when none is left or the process did not start.
pub fn spawn_window_with_urls(profile: &Profile, urls: &[url::Url]) -> bool {
    let urls: Vec<&url::Url> = urls.iter().filter(|url| can_open_in_new_window(url)).take(crate::performance::MAX_OPEN_URLS).collect();
    !urls.is_empty() && profile_command(profile, true, urls).is_some_and(|mut command| command.spawn().is_ok())
}

/// Both callers open a window for a profile that is already open, on purpose. The new window
/// intentionally shares that profile's session and WebView2 folder, so the launch path must not
/// refuse it as a duplicate. `--new-window` is what tells it so.
fn spawn_window_inner(profile: &Profile, url: Option<&url::Url>) -> bool {
    profile_command(profile, true, url).is_some_and(|mut command| command.spawn().is_ok())
}

fn ensure_profiles_dir(app_data: &Path) -> Result<(), ProfileError> {
    let profiles = profiles_dir(app_data);
    fs::create_dir_all(&profiles).map_err(|_| ProfileError::Io)?;
    if is_plain_dir(&profiles) {
        Ok(())
    } else {
        Err(ProfileError::OutsideProfiles)
    }
}

fn create_profile_dir(root: &Path) -> Result<(), ProfileError> {
    match fs::create_dir(root) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(ProfileError::AlreadyExists)
        }
        Err(_) => Err(ProfileError::Io),
    }
}

/// A directory that is not a symlink, junction or other reparse point.
fn is_plain_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            if std::os::windows::fs::MetadataExt::file_attributes(&meta) & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
            meta.is_dir() && !meta.file_type().is_symlink()
        }
        Err(_) => false,
    }
}

/// True when the profile's session lock is held open by a live Bowser (the session file is held
/// with no sharing). A stale lock left by a crash can be opened and does not block deletion.
fn is_locked_by_running_session(profile_root: &Path) -> bool {
    let lock = profile_root.join(LOCK_FILE_NAME);
    if !lock.exists() {
        return false;
    }
    crate::session::open_marker(OpenOptions::new().read(true).write(true), &lock)
        .is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_test_without_a_guard_never_reaches_the_real_profile() {
        let root = app_data_dir().expect("a test root");
        let settings = active().expect("a test profile").settings_file();
        assert!(settings.starts_with(&root), "{settings:?} under {root:?}");
        assert!(root.starts_with(std::env::temp_dir()), "{root:?} is a throwaway directory");
        if let Some(real) = real_app_data_dir() {
            assert!(!settings.starts_with(&real), "{settings:?} is in the person's profile {real:?}");
        }
    }

    #[test]
    fn isolated_app_profiles_restore_scope_and_remove_only_their_owned_root() {
        let outer = TestProfileGuard::isolated();
        let outer_path = active().unwrap().settings_file();
        let inner_root;
        {
            let inner = TestProfileGuard::isolated();
            inner_root = inner.root.clone();
            assert_ne!(active().unwrap().settings_file(), outer_path);
        }
        assert!(!inner_root.exists());
        assert_eq!(active().unwrap().settings_file(), outer_path);
        let outer_root = outer.root.clone();
        drop(outer);
        assert!(!outer_root.exists());
    }

    #[test]
    fn parallel_app_profiles_keep_real_settings_writes_separate() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let workers: Vec<_> = (0..2).map(|_| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let profile = TestProfileGuard::isolated();
                let path = active().unwrap().settings_file();
                barrier.wait();
                for _ in 0..8 {
                    crate::settings::save(&path, &crate::settings::Settings::default()).unwrap();
                    crate::settings::read_strict(&path).unwrap();
                }
                assert!(path.is_file());
                (path, profile.root.clone())
            })
        }).collect();
        let paths: Vec<_> = workers.into_iter().map(|worker| worker.join().unwrap()).collect();
        assert_ne!(paths[0].0, paths[1].0);
        assert!(paths.iter().all(|(_, root)| !root.exists()));
    }



    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bowser-profile-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_window_position_is_two_bounded_integers() {
        assert_eq!(parse_window_at("120,-40"), Some((120, -40)));
        assert_eq!(parse_window_at(" 5 , 6 "), Some((5, 6)));
        for bad in ["", "1", "1,2,3", "a,b", "1,999999"] {
            assert_eq!(parse_window_at(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_new_window_accepts_only_a_plain_http_https_or_file_address() {
        let ok = [
            "https://example.com/a",
            "http://example.com",
            "file:///C:/page.html",
        ];
        for address in ok {
            assert!(can_open_in_new_window(&url::Url::parse(address).unwrap()), "{address}");
        }
        let refused = [
            "bowser://settings",
            "javascript:alert(1)",
            "https://user:pass@example.com/",
            "https://user@example.com/",
        ];
        for address in refused {
            assert!(!can_open_in_new_window(&url::Url::parse(address).unwrap()), "{address}");
        }
    }

    #[test]
    fn valid_names_are_accepted() {
        let longest = "n".repeat(32);
        for name in ["Work", "work_2", "a-b", "x", longest.as_str()] {
            assert!(validate_name(name).is_ok(), "{name} should be valid");
        }
    }

    #[test]
    fn malformed_and_traversal_names_are_rejected() {
        let long = "n".repeat(33);
        let bad = [
            "",
            ".",
            "..",
            "../x",
            "x/..",
            "a/b",
            "a\\b",
            "/abs",
            "\\abs",
            "C:evil",
            "C:\\evil",
            "\\\\server\\share",
            "trailing.",
            "trailing ",
            " leading",
            "has space",
            "dot.name",
            "émoji",
            "tab\tname",
            "nul\0",
            long.as_str(),
        ];
        for name in bad {
            assert_eq!(
                validate_name(name),
                Err(ProfileError::InvalidName),
                "{name:?}"
            );
        }
    }

    #[test]
    fn device_names_and_default_are_rejected_in_any_case() {
        for name in [
            "CON", "con", "Nul", "PRN", "AUX", "COM1", "com9", "LPT1", "lpt9",
        ] {
            assert_eq!(
                validate_name(name),
                Err(ProfileError::InvalidName),
                "{name}"
            );
        }
        for name in ["default", "Default", "DEFAULT"] {
            assert_eq!(
                validate_name(name),
                Err(ProfileError::ReservedName),
                "{name}"
            );
        }
    }

    #[test]
    fn default_profile_paths_are_unchanged() {
        let app = Path::new(r"C:\Users\u\AppData\Local\Bowser");
        let profile = Profile::default_in(app);
        assert!(profile.is_default());
        assert_eq!(profile.listed_name(), DEFAULT_NAME);
        assert_eq!(profile.root(), app);
        assert_eq!(profile.webview2_dir(), app.join("WebView2"));
        assert_eq!(profile.session_dir(), app);
        assert_eq!(profile.blocker_dir(), app);
        assert_eq!(profile.settings_file(), app.join("settings.txt"));
        assert_eq!(profile.tab_groups_file(), app.join("tab-groups.txt"));
        assert_eq!(
            profile.search_provider_file(),
            app.join("search-provider.txt")
        );
        assert_eq!(profile.passwords_file(), app.join("Passwords.dat"));
        assert_eq!(profile.bookmarks_file(), app.join("bookmarks.txt"));
        assert_eq!(profile.history_file(), app.join("history.txt"));
        assert_eq!(
            profile.privacy_stats_file(),
            app.join(crate::privacy_stats::FILE_NAME)
        );
        assert_eq!(profile.extensions_dir(), app.join("Extensions"));
        assert_eq!(profile.extensions_file(), app.join("extensions.txt"));
        assert_eq!(profile.title_suffix(), "");
    }

    #[test]
    fn named_profile_paths_live_under_profiles() {
        let app = Path::new(r"C:\data\Bowser");
        let profile = Profile::named(app, "Work").unwrap();
        let root = app.join("Profiles").join("Work");
        assert_eq!(profile.name(), Some("Work"));
        assert!(!profile.is_default());
        assert_eq!(profile.root(), root);
        assert_eq!(profile.webview2_dir(), root.join("WebView2"));
        assert_eq!(profile.session_dir(), root);
        assert_eq!(profile.passwords_file(), root.join("Passwords.dat"));
        assert_eq!(
            profile.privacy_stats_file(),
            root.join(crate::privacy_stats::FILE_NAME)
        );
        assert_eq!(profile.extensions_dir(), root.join("Extensions"));
        assert_eq!(profile.extensions_file(), root.join("extensions.txt"));
        assert_eq!(profile.settings_file(), root.join("settings.txt"));
        assert_eq!(profile.title_suffix(), " [W Work]");
        assert!(Profile::named(app, "../Work").is_err());
        assert_eq!(
            Profile::for_listed_name(app, "default").unwrap(),
            Profile::default_in(app)
        );
        assert_eq!(Profile::for_listed_name(app, "Work").unwrap(), profile);
    }

    #[test]
    fn listing_returns_default_then_valid_plain_folders() {
        let app = temp_root("list");
        assert_eq!(list(&app), vec![DEFAULT_NAME.to_owned()]);
        let profiles = app.join("Profiles");
        fs::create_dir_all(profiles.join("beta")).unwrap();
        fs::create_dir_all(profiles.join("Alpha")).unwrap();
        fs::create_dir_all(profiles.join("bad.name")).unwrap();
        fs::write(profiles.join("file-profile"), "x").unwrap();
        assert_eq!(list(&app), vec!["default", "Alpha", "beta"]);
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn auto_names_are_sequential_and_skip_taken_names() {
        assert_eq!(auto_name(1), "Profile-1");
        let app = temp_root("auto");
        let first = create_auto(&app).unwrap();
        assert_eq!(first.name(), Some("Profile-1"));
        fs::create_dir_all(app.join("Profiles").join("Profile-2")).unwrap();
        let third = create_auto(&app).unwrap();
        assert_eq!(third.name(), Some("Profile-3"));
        assert_eq!(
            create_named(&app, "profile-1"),
            Err(ProfileError::AlreadyExists)
        );
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn delete_removes_only_the_named_profile() {
        let app = temp_root("delete");
        let running = Profile::default_in(&app);
        let keep = create_named(&app, "Keep").unwrap();
        create_named(&app, "Gone").unwrap();
        fs::write(keep.root().join("marker.txt"), "keep").unwrap();

        assert_eq!(
            delete(&app, "default", &running),
            Err(ProfileError::ReservedName)
        );
        assert_eq!(delete(&app, "..", &running), Err(ProfileError::InvalidName));
        assert_eq!(
            delete(&app, "Missing", &running),
            Err(ProfileError::NotFound)
        );
        let gone = Profile::named(&app, "Gone").unwrap();
        assert_eq!(delete(&app, "Gone", &gone), Err(ProfileError::InUse));

        delete(&app, "Gone", &running).unwrap();
        assert!(!app.join("Profiles").join("Gone").exists());
        assert!(keep.root().join("marker.txt").exists());
        assert_eq!(list(&app), vec!["default", "Keep"]);
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn delete_refuses_a_stale_running_marker_held_open() {
        let app = temp_root("locked");
        let running = Profile::default_in(&app);
        let held = create_named(&app, "Held").unwrap();
        let lock = held.root().join(LOCK_FILE_NAME);
        let _guard = crate::session::open_marker(OpenOptions::new().write(true).create(true), &lock)
            .unwrap();
        assert_eq!(delete(&app, "Held", &running), Err(ProfileError::InUse));
        assert!(held.root().exists());
        drop(_guard);
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn delete_never_follows_a_link_out_of_profiles() {
        let app = temp_root("escape");
        let outside = temp_root("escape-outside");
        fs::write(outside.join("precious.txt"), "keep").unwrap();
        fs::create_dir_all(app.join("Profiles")).unwrap();
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir;
        #[cfg(unix)]
        use std::os::unix::fs::symlink as symlink_dir;
        if symlink_dir(&outside, app.join("Profiles").join("Link")).is_err() {
            // Creating symlinks needs a privilege some accounts lack; the check is then moot.
            let _ = fs::remove_dir_all(&app);
            let _ = fs::remove_dir_all(&outside);
            return;
        }
        let running = Profile::default_in(&app);
        assert_eq!(delete(&app, "Link", &running), Err(ProfileError::NotFound));
        assert!(outside.join("precious.txt").exists());
        assert!(list(&app).iter().all(|name| name != "Link"));
        let _ = fs::remove_dir_all(&app);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn metadata_round_trip_preserves_unknown_keys() {
        let app = temp_root("metadata");
        let profile = Profile::default_in(&app);
        let metadata = ProfileMetadata::parse("avatar=leaf\naccent=violet\nfuture-key=kept\n");
        metadata.save(&profile).unwrap();
        let loaded = ProfileMetadata::load(&profile);
        assert_eq!(loaded.avatar, "leaf");
        assert_eq!(loaded.accent, "violet");
        assert_eq!(
            loaded.unknown.get("future-key").map(String::as_str),
            Some("kept")
        );
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn display_names_allow_spaces_and_unicode_and_reject_blanks_and_controls() {
        assert_eq!(validate_display_name("  Work stuff  ").unwrap(), "Work stuff");
        assert_eq!(validate_display_name("Café ☕").unwrap(), "Café ☕");
        let longest = "é".repeat(MAX_DISPLAY_NAME_CHARS);
        assert!(validate_display_name(&longest).is_ok());
        for bad in ["", "   ", "line\nbreak", "tab\tname", "evil\u{202e}txt", "zero\u{200b}width", &"x".repeat(MAX_DISPLAY_NAME_CHARS + 1)] {
            assert_eq!(validate_display_name(bad), Err(ProfileError::InvalidDisplayName), "{bad:?}");
        }
        // A hand-edited bad name is ignored rather than shown.
        assert_eq!(ProfileMetadata::parse("name=\u{7}\n").name, None);
        assert_eq!(ProfileMetadata::parse("name=Home\n").name.as_deref(), Some("Home"));
    }

    #[test]
    fn creating_a_named_profile_derives_a_folder_and_a_fresh_accent() {
        let app = temp_root("create-display");
        let work = create_with_display_name(&app, "Work stuff").unwrap();
        assert_eq!(work.name(), Some("Work-stuff"));
        assert_eq!(work.display_name(), "Work stuff");
        assert_eq!(work.app_user_model_id().as_deref(), Some("Bowser.Profile.Work-stuff"));
        assert_eq!(create_with_display_name(&app, "WORK STUFF"), Err(ProfileError::NameTaken));
        let again = create_with_display_name(&app, "Work stuff!").unwrap();
        assert_eq!(again.name(), Some("Work-stuff-2"));
        let fun = create_with_display_name(&app, "☕☕").unwrap();
        assert_eq!(fun.name(), Some("Profile-1"));
        assert_eq!(fun.display_name(), "☕☕");
        let accents: Vec<String> = summaries(&app).into_iter().map(|s| s.metadata.accent).collect();
        // default (blue, no file), then the three new ones in creation order of accents.
        assert_eq!(ProfileMetadata::load(&work).accent, "violet");
        assert_eq!(ProfileMetadata::load(&again).accent, "teal");
        assert_eq!(ProfileMetadata::load(&fun).accent, "amber");
        assert_eq!(accents.len(), 4);
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn display_names_change_in_place_for_any_profile_including_the_open_one() {
        let app = temp_root("set-display");
        let default = Profile::default_in(&app);
        assert_eq!(default.display_name(), "Default");
        assert_eq!(default.title_suffix(), "");
        assert_eq!(set_display_name(&app, DEFAULT_NAME, " Personal ").unwrap(), "Personal");
        assert_eq!(default.display_name(), "Personal");
        assert!(default.title_suffix().contains("Personal"));
        assert!(default.app_user_model_id().is_none());
        let work = create_named(&app, "Work").unwrap();
        fs::write(work.root().join("marker"), "kept").unwrap();
        assert_eq!(set_display_name(&app, "Work", "personal"), Err(ProfileError::NameTaken));
        assert_eq!(set_display_name(&app, "Work", "Work"), Ok("Work".to_owned()));
        set_display_name(&app, "Work", "Office").unwrap();
        assert_eq!(work.display_name(), "Office");
        assert_eq!(work.name(), Some("Work"), "the folder id never changes");
        assert_eq!(fs::read_to_string(work.root().join("marker")).unwrap(), "kept");
        set_look(&app, "Work", Some("moon"), Some("rose")).unwrap();
        let metadata = ProfileMetadata::load(&work);
        assert_eq!((metadata.avatar.as_str(), metadata.accent.as_str()), ("moon", "rose"));
        assert_eq!(metadata.name.as_deref(), Some("Office"));
        assert_eq!(set_look(&app, "Work", Some("bogus"), None), Err(ProfileError::InvalidMetadata));
        assert_eq!(set_display_name(&app, "Missing", "X"), Err(ProfileError::NotFound));
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn a_data_root_tag_is_stable_and_ignores_case() {
        let tag = root_tag(Path::new(r"C:\Users\u\AppData\Local\Bowser-Dev"));
        assert_eq!(tag, root_tag(Path::new(r"c:\users\U\appdata\local\bowser-dev")));
        assert_ne!(tag, root_tag(Path::new(r"C:\Users\u\AppData\Local\Bowser")));
    }

    #[test]
    fn folder_ids_from_display_names_are_always_valid_names() {
        assert_eq!(folder_id_for("Work stuff").as_deref(), Some("Work-stuff"));
        assert_eq!(folder_id_for("  ..Kids / School.. ").as_deref(), Some("Kids-School"));
        assert_eq!(folder_id_for("con"), None);
        assert_eq!(folder_id_for("default"), None);
        assert_eq!(folder_id_for("日本"), None);
        let long = folder_id_for(&"a".repeat(40)).unwrap();
        assert_eq!(long.len(), MAX_NAME_LEN);
    }

    #[test]
    fn guest_profile_is_unique_and_cleanup_removes_only_its_directory() {
        let app = temp_root("guest-cleanup");
        let first = Profile::guest_in(&app).unwrap();
        let second = Profile::guest_in(&app).unwrap();
        assert_ne!(first.root(), second.root());
        fs::write(first.root().join("guest-data"), "private").unwrap();
        fs::create_dir_all(first.web_apps_dir()).unwrap();
        fs::write(first.web_apps_dir().join("cookies"), "private").unwrap();
        assert_eq!(first.web_apps_dir(), first.root().join("WebApps"));
        cleanup_guest(&first).unwrap();
        assert!(!first.root().exists());
        assert!(second.root().exists());
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn guest_session_guard_cleans_up_after_early_exit() {
        let app = temp_root("guest-guard");
        let guest = Profile::guest_in(&app).unwrap();
        let root = guest.root().to_path_buf();
        {
            let _session = GuestSession::start(&guest).unwrap();
            assert!(root.exists());
            assert!(is_locked_by_running_session(&root));
        }
        assert!(!root.exists());
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn guest_sweep_removes_only_unlocked_guest_directories() {
        let app = temp_root("guest-sweep");
        let guest_root = app.join(GUEST_DIR_NAME);
        let stale = guest_root.join("stale");
        let live = guest_root.join("live");
        fs::create_dir_all(&stale).unwrap();
        fs::create_dir_all(&live).unwrap();
        fs::write(stale.join("data"), "private").unwrap();
        let _lock = crate::session::open_marker(OpenOptions::new().write(true).create(true), &live.join(LOCK_FILE_NAME))
            .unwrap();
        sweep_stale_guests(&app).unwrap();
        assert!(!stale.exists());
        assert!(live.exists());
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn guest_sweep_ignores_an_empty_guest_folder_and_a_missing_one() {
        let app = temp_root("guest-sweep-empty");
        sweep_stale_guests(&app).unwrap();
        fs::create_dir_all(app.join(GUEST_DIR_NAME)).unwrap();
        sweep_stale_guests(&app).unwrap();
        assert!(app.join(GUEST_DIR_NAME).is_dir());
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn remembering_the_same_profile_does_not_rewrite_the_file() {
        let app = temp_root("last-profile-same");
        let work = create_named(&app, "Work").unwrap();
        remember_last_profile(&app, "Work").unwrap();
        let file = app.join(LAST_PROFILE_FILE_NAME);
        let aged = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::File::options().write(true).open(&file).unwrap().set_modified(aged).unwrap();
        remember_last_profile(&app, "Work").unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), aged);
        remember_last_profile(&app, "default").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "default\n");
        remember_last_profile(&app, "default").unwrap();
        assert_eq!(startup_profile(&app, None, true).unwrap(), Profile::default_in(&app));
        let _ = work;
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn history_preference_is_read_once_and_follows_the_setter() {
        let app = temp_root("history-pref");
        let profile = Profile::default_in(&app);
        assert!(profile.history_enabled(), "a missing file means history on");
        fs::write(profile.history_enabled_file(), "0\n").unwrap();
        assert!(profile.history_enabled(), "the answer is remembered, not reread");
        profile.set_history_enabled(false).unwrap();
        assert!(!profile.history_enabled());
        profile.set_history_enabled(true).unwrap();
        assert!(profile.history_enabled());
        assert_eq!(fs::read_to_string(profile.history_enabled_file()).unwrap(), "1\n");
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn last_profile_selection_falls_back_and_explicit_profile_wins() {
        let app = temp_root("last-profile");
        assert!(remember_last_profile(&app, "Work").is_err());
        let work = create_named(&app, "Work").unwrap();
        remember_last_profile(&app, "Work").unwrap();
        assert_eq!(startup_profile(&app, None, true).unwrap(), work);
        assert_eq!(
            startup_profile(&app, None, false).unwrap(),
            Profile::default_in(&app)
        );
        assert_eq!(
            startup_profile(&app, Some("default"), true).unwrap(),
            Profile::default_in(&app)
        );
        fs::remove_dir_all(work.root()).unwrap();
        assert_eq!(
            startup_profile(&app, None, true).unwrap(),
            Profile::default_in(&app)
        );
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    fn import_offer_choice_is_per_profile_and_guest_never_persists() {
        let app = temp_root("import-offer");
        let default = Profile::default_in(&app);
        assert!(default.import_offer_pending());
        default.remember_import_offer_choice().unwrap();
        assert!(!default.import_offer_pending());
        let named = create_named(&app, "Work").unwrap();
        assert!(named.import_offer_pending());
        let guest = Profile::guest_in(&app).unwrap();
        guest.remember_import_offer_choice().unwrap();
        assert!(!guest.root().join(IMPORT_OFFER_FILE_NAME).exists());
        assert!(default.root().join(IMPORT_OFFER_FILE_NAME).exists());
        let _ = fs::remove_dir_all(&app);
    }

    #[test]
    #[cfg(windows)]
    fn every_persisted_path_resolves_under_the_data_root() {
        let root = Path::new(r"D:\sandbox\bowser-data");
        let profiles = [
            Profile::default_in(root),
            Profile::named(root, "Work").unwrap(),
        ];
        for profile in &profiles {
            let table: Vec<(&str, PathBuf)> = vec![
                ("root", profile.root().to_path_buf()),
                ("notes", profile.notes_file()),
                ("tasks", profile.tasks_file()),
                ("saved sessions", profile.saved_sessions_file()),
                ("history", profile.history_file()),
                ("history enabled", profile.history_enabled_file()),
                ("downloads", profile.downloads_file()),
                ("bookmarks", profile.bookmarks_file()),
                ("bookmarks v2", profile.bookmarks_v2_file()),
                ("sidebar", profile.sidebar_file()),
                ("favicons", profile.favicons_dir()),
                ("webview2", profile.webview2_dir()),
                ("web apps", profile.web_apps_dir()),
                ("session", profile.session_dir().join(crate::session::LOCK_NAME)),
                ("blocker", profile.blocker_dir().join("blocker-sites.txt")),
                ("settings", profile.settings_file()),
                ("metadata", profile.metadata_file()),
                ("tab groups", profile.tab_groups_file()),
                ("workspaces", profile.workspaces_file()),
                ("search provider", profile.search_provider_file()),
                ("passwords", profile.passwords_file()),
                ("autofill", profile.autofill_file()),
                ("privacy stats", profile.privacy_stats_file()),
                ("permissions", profile.permissions_file()),
                ("site prefs", profile.site_prefs_file()),
                ("extensions dir", profile.extensions_dir()),
                ("extensions", profile.extensions_file()),
            ];
            for (what, path) in table {
                assert!(path.starts_with(root), "{what}: {}", path.display());
            }
        }
        // App-wide files hang off the same root.
        assert!(profiles_dir(root).starts_with(root));
        assert!(root.join(LAST_PROFILE_FILE_NAME).starts_with(root));
        let layout = crate::updater::Layout::new(PathBuf::from(r"C:\app\bowser.exe"), root);
        assert!(
            layout
                .staged_exe(crate::updater::Version(1, 2, 3))
                .starts_with(root)
        );
        let guest_parent = temp_root("root-guest");
        let guest = Profile::guest_in(&guest_parent).unwrap();
        assert!(guest.root().starts_with(&guest_parent));
        let _ = fs::remove_dir_all(&guest_parent);
    }
}
