//! Installed Linux builds follow a separate HTTPS pin on the linux-support branch.
//! A verified update is private to this user. The package manager retains the base executable.
use super::storage_dir;
use crate::{performance::LaunchOptions, profile, update_version::Version};
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
use webkit6::glib;

const REPOSITORY: &str = "grantcharlie1000-tech/Bowser";
const ARCH: &str = env::consts::ARCH;
const MAX_PIN: u64 = 16384;
const MAX_BINARY: u64 = 64 * 1024 * 1024;
const INTERVAL: u64 = 3600;
pub const REVISION: &str = include_str!("../../packaging/linux/revision");

type Build = (Version, u32);

fn current() -> Build {
    (
        Version::current(),
        REVISION.trim().parse().expect("Linux package revision"),
    )
}

fn supported_machine() -> Option<u16> {
    match ARCH {
        "x86_64" => Some(62),
        "aarch64" => Some(183),
        _ => None,
    }
}

struct Pin {
    build: Build,
    bytes: u64,
    sha256: String,
}

fn checksum(data: &[u8]) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Sha256, data)
        .unwrap()
        .to_string()
}

impl Pin {
    fn parse(data: &[u8]) -> Option<Self> {
        if data.len() > MAX_PIN as usize {
            return None;
        }
        let json: serde_json::Value = serde_json::from_slice(data).ok()?;
        let version = Version::parse(json["version"].as_str()?)?;
        let revision = u32::try_from(json["revision"].as_u64()?).ok()?;
        let bytes = json["bytes"].as_u64()?;
        let sha256 = json["sha256"].as_str()?;
        if json["repository"] != REPOSITORY
            || json["platform"] != format!("linux-{ARCH}")
            || json["version"] != version.to_string()
            || revision == 0
            || !(64..=MAX_BINARY).contains(&bytes)
            || sha256.len() != 64
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(Self {
            build: (version, revision),
            bytes,
            sha256: sha256.to_ascii_lowercase(),
        })
    }

    fn url(&self) -> String {
        let (version, revision) = self.build;
        format!(
            "https://github.com/{REPOSITORY}/releases/download/linux-v{version}-{revision}/bowser-linux-{ARCH}"
        )
    }

    fn verify(&self, data: &[u8]) -> bool {
        data.len() as u64 == self.bytes
            && data.starts_with(b"\x7fELF\x02\x01\x01")
            && supported_machine() == Some(u16::from_le_bytes([data[18], data[19]]))
            && checksum(data) == self.sha256
    }

    fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("bowser-{}", self.sha256))
    }
}

pub(crate) fn fetch(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    // Ignore user curl configuration. The endpoint and the release path are fixed above.
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "5",
            "--max-time",
            "90",
            "--connect-timeout",
            "10",
            "--max-filesize",
            &limit.to_string(),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Install curl to check for updates.")?;
    let mut data = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(limit + 1)
        .read_to_end(&mut data);
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() || read.is_err() || data.len() as u64 > limit {
        return Err("Cannot download the Linux release. Check the connection and that a release has been published.".into());
    }
    Ok(data)
}

fn own_file(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    let Ok(me) = fs::metadata("/proc/self") else {
        return false;
    };
    meta.uid() == me.uid() && meta.mode() & 0o022 == 0 && !meta.is_symlink()
}

fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    if !own_file(path) || !path.is_file() {
        return None;
    }
    let mut bytes = vec![];
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn write(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[derive(Debug, PartialEq)]
pub enum Status {
    Skipped,
    Latest,
    Ready(String),
}

#[derive(Clone)]
pub struct Channel {
    dir: PathBuf,
}

/// A launcher must outlast the staged binary it was created from.
pub(super) fn launcher() -> std::io::Result<PathBuf> {
    let exe = env::current_exe()?;
    if let Some(home) = env::var_os("HOME").map(PathBuf::from)
        && exe.parent() == Some(&home.join(".local/share/Bowser/linux-updates"))
        && let Some(base) = [
            PathBuf::from("/usr/bin/bowser"),
            PathBuf::from("/usr/local/bin/bowser"),
            home.join(".local/bin/bowser"),
        ]
        .into_iter()
        .find(|path| path.is_file())
    {
        return Ok(base);
    }
    Ok(exe)
}

impl Channel {
    pub fn installed(options: &LaunchOptions) -> Option<Self> {
        supported_machine()?;
        if options.agent
            || options.dev
            || options.guest
            || options.data_dir.is_some()
            || profile::data_root_override().is_some()
            || fs::metadata("/proc/self").ok()?.uid() == 0
        {
            return None;
        }
        let exe = env::current_exe().ok()?;
        let home = PathBuf::from(env::var_os("HOME")?);
        if !home.is_absolute() || !own_file(&home) {
            return None;
        }
        let dir = home.join(".local/share/Bowser/linux-updates");
        if exe != Path::new("/usr/bin/bowser")
            && exe != Path::new("/usr/local/bin/bowser")
            && exe != home.join(".local/bin/bowser")
            && exe.parent() != Some(&dir)
        {
            return None;
        }
        Some(Self { dir })
    }

    fn prepare(&self) -> Result<(), String> {
        storage_dir(&self.dir)?;
        if !own_file(&self.dir) {
            return Err(
                "Update folder must be owned by you and not writable by other users.".into(),
            );
        }
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        read(&self.dir.join("automatic"), 8).as_deref() == Some(b"on")
    }

    pub fn enable(&self, on: bool) -> Result<(), String> {
        self.prepare()?;
        write(
            &self.dir.join("automatic"),
            if on { b"on" } else { b"off" },
            0o600,
        )
        .map_err(|e| e.to_string())
    }

    fn stored(&self, newer_only: bool) -> Option<Pin> {
        if !own_file(&self.dir) {
            return None;
        }
        let pin = Pin::parse(&read(&self.dir.join("release.json"), MAX_PIN)?)?;
        // The version already running needs no offer or repeated binary
        // reads when the user changes an unrelated setting.
        if newer_only && pin.build <= current() {
            return None;
        }
        let data = read(&pin.path(&self.dir), pin.bytes)?;
        pin.verify(&data).then_some(pin)
    }

    pub fn ready_version(&self) -> Option<String> {
        self.ready()
            .map(|pin| format!("{}-{}", pin.build.0, pin.build.1))
    }

    fn ready(&self) -> Option<Pin> {
        self.stored(true)
    }

    pub fn check(&self, automatic: bool) -> Result<Status, String> {
        self.check_with(automatic, fetch)
    }

    fn check_with(
        &self,
        automatic: bool,
        download: impl Fn(&str, u64) -> Result<Vec<u8>, String>,
    ) -> Result<Status, String> {
        if automatic && !self.enabled() {
            return Ok(Status::Skipped);
        }
        self.prepare()?;
        let lock = fs::File::open(&self.dir).map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "An update check is in progress.")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let stamp = self.dir.join("last-check");
        if automatic
            && let Some(last) =
                read(&stamp, 32).and_then(|v| String::from_utf8(v).ok()?.parse::<u64>().ok())
            && now >= last
            && now - last < INTERVAL
        {
            return Ok(Status::Skipped);
        }
        write(&stamp, now.to_string().as_bytes(), 0o600).map_err(|e| e.to_string())?;
        let url = format!(
            "https://raw.githubusercontent.com/{REPOSITORY}/linux-support/stable/linux-{ARCH}.json"
        );
        let manifest = download(&url, MAX_PIN)?;
        let pin = Pin::parse(&manifest).ok_or("Invalid Linux release information.")?;
        let previous = self.stored(false);
        if let Some(existing) = &previous
            && existing.build > current()
            && existing.build >= pin.build
        {
            return Ok(Status::Ready(
                "An update is ready. Close all Bowser windows and reopen.".into(),
            ));
        }
        if pin.build <= current() {
            return Ok(Status::Latest);
        }
        let data = download(&pin.url(), pin.bytes)?;
        if !pin.verify(&data) {
            return Err(
                "The Linux download failed verification. The installed version was kept.".into(),
            );
        }
        if automatic && !self.enabled() {
            return Ok(Status::Skipped);
        }
        let path = pin.path(&self.dir);
        write(&path, &data, 0o700).map_err(|e| e.to_string())?;
        write(&self.dir.join("release.json"), &manifest, 0o600).map_err(|e| e.to_string())?;
        if let Some(previous) = previous
            && previous.sha256 != pin.sha256
        {
            // Keep the running executable reachable when it starts a different profile.
            let _ = fs::rename(previous.path(&self.dir), self.dir.join("previous"));
        }
        let (version, revision) = pin.build;
        Ok(Status::Ready(format!(
            "Bowser {version}-{revision} is ready. Close all windows and reopen."
        )))
    }
}

pub fn activate(options: &LaunchOptions) {
    let Some(channel) = Channel::installed(options) else {
        return;
    };
    if let Some(pin) = channel.ready() {
        let path = pin.path(&channel.dir);
        if env::current_exe().is_ok_and(|current| current == path) {
            return;
        }
        // Verify both the loader and the full Linux build before replacing this process.
        let compatible = Command::new("/usr/bin/timeout")
            .arg("8s")
            .arg(&path)
            .arg("--build-version")
            .output()
            .is_ok_and(|out| {
                out.status.success()
                    && out.stdout == format!("{}-{}\n", pin.build.0, pin.build.1).as_bytes()
            });
        if !compatible {
            eprintln!("Bowser: the Linux update cannot run here. Using the installed version.");
            return;
        }
        let error = Command::new(path).args(env::args_os().skip(1)).exec();
        eprintln!("Bowser: cannot start the update, using installed version: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    fn fixture() -> (Vec<u8>, serde_json::Value) {
        let bytes = fs::read("/bin/true").unwrap();
        let pin = json!({"version":"9.0.1","revision":3,"repository":REPOSITORY,"platform":format!("linux-{ARCH}"),"bytes":bytes.len(),"sha256":checksum(&bytes)});
        (bytes, pin)
    }

    fn channel(name: &str) -> Channel {
        Channel {
            dir: env::temp_dir().join(format!("bowser-linux-update-{}-{name}", std::process::id())),
        }
    }

    #[test]
    fn validates_release_identity_bounds_and_elf_architecture() {
        let (mut bytes, manifest) = fixture();
        for (key, bad) in [
            ("version", json!("../other")),
            ("repository", json!("evil")),
            ("revision", json!(0)),
            ("platform", json!("windows")),
            ("bytes", json!(MAX_BINARY + 1)),
            ("sha256", json!("invalid")),
        ] {
            let mut pin = manifest.clone();
            pin[key] = bad;
            assert!(Pin::parse(pin.to_string().as_bytes()).is_none());
        }
        let mut pin = Pin::parse(manifest.to_string().as_bytes()).unwrap();
        assert!(pin.verify(&bytes));
        assert!(!pin.verify(&bytes[..bytes.len() - 1]));
        bytes[18] = 0;
        pin.sha256 = checksum(&bytes);
        assert!(!pin.verify(&bytes));
    }

    #[test]
    fn automatic_updates_are_opt_in_rate_limited_and_reverified() {
        let c = channel("automatic");
        let (bytes, pin) = fixture();
        let calls = Cell::new(0);
        let fetch = |url: &str, _| {
            calls.set(calls.get() + 1);
            if url.ends_with(".json") {
                assert_eq!(
                    url,
                    format!(
                        "https://raw.githubusercontent.com/{REPOSITORY}/linux-support/stable/linux-{ARCH}.json"
                    )
                );
                return Ok(pin.to_string().into_bytes());
            }
            assert_eq!(
                url,
                format!(
                    "https://github.com/{REPOSITORY}/releases/download/linux-v9.0.1-3/bowser-linux-{ARCH}"
                )
            );
            Ok(bytes.clone())
        };
        assert_eq!(c.check_with(true, fetch).unwrap(), Status::Skipped);
        assert_eq!(calls.get(), 0);
        c.enable(true).unwrap();
        assert!(matches!(
            c.check_with(true, fetch).unwrap(),
            Status::Ready(_)
        ));
        assert_eq!(calls.get(), 2);
        assert_eq!(c.check_with(true, fetch).unwrap(), Status::Skipped);
        assert_eq!(calls.get(), 2);
        let path = c.ready().unwrap().path(&c.dir);
        fs::write(path, b"changed").unwrap();
        assert!(c.ready().is_none());
        c.enable(false).unwrap();
        assert!(!c.enabled());
        fs::remove_dir_all(c.dir).unwrap();
    }

    #[test]
    fn corrupt_or_older_releases_never_replace_a_good_update() {
        let c = channel("bad");
        let (bytes, mut pin) = fixture();
        c.check_with(false, |url, _| {
            Ok(if url.ends_with(".json") {
                pin.to_string().into_bytes()
            } else {
                bytes.clone()
            })
        })
        .unwrap();
        let expected = c.ready().unwrap().build;
        pin["version"] = json!("10.0.0");
        assert!(
            c.check_with(false, |url, _| Ok(if url.ends_with(".json") {
                pin.to_string().into_bytes()
            } else {
                vec![0; bytes.len()]
            }))
            .is_err()
        );
        assert_eq!(c.ready().unwrap().build, expected);
        pin["version"] = json!("0.0.1");
        c.check_with(false, |url, _| {
            assert!(url.ends_with(".json"));
            Ok(pin.to_string().into_bytes())
        })
        .unwrap();
        assert_eq!(c.ready().unwrap().build, expected);
        fs::remove_dir_all(c.dir).unwrap();
    }
}
