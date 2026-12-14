//! GTK owns the top-level windows. Trusted controls and websites run in separate WebKit contexts.
mod agent_host;
mod browser;
mod diagnostics;
mod engine;
pub(crate) mod fetch;
mod model;
mod page_memory;
mod restore;
mod ui;
pub(crate) mod updates;

use crate::{agent, performance::LaunchOptions, profile};
use std::{fs, os::unix::fs::DirBuilderExt, path::Path};
use webkit6::gtk;

fn create_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("Cannot create {}: {error}", path.display()))
}

// No WebKit store or agent session may follow a directory link to another profile.
fn storage_dir(path: &Path) -> Result<(), String> {
    create_dir(path)?;
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(format!("Not a plain directory: {}", path.display()));
    }
    Ok(())
}

fn prepare(options: &LaunchOptions) -> Result<Option<TemporaryRoot>, String> {
    let mut temporary = None;
    if let Some(dir) = options.data_dir.as_ref() {
        if options.data_dir_ephemeral {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .map_err(|e| e.to_string())?;
            temporary = Some(TemporaryRoot(dir.clone()));
        } else {
            create_dir(dir)?;
        }
        profile::set_data_root(dir.clone()).map_err(|e| e.to_string())?;
    }
    let root = profile::app_data_dir().ok_or("Set HOME, XDG_DATA_HOME or --data-dir")?;
    create_dir(&root)?;
    profile::set_dev_launch(options.dev);
    let isolated =
        options.agent || options.benchmark_log.is_some() || options.diagnostic_log.is_some();
    if isolated || options.dev {
        // Check the actual directory too, after following symlinks and '..'.
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let real = profile::real_app_data_dir().ok_or("Cannot locate the regular profile")?;
        let web = options
            .user_data_dir
            .as_ref()
            .map(|p| p.canonicalize())
            .transpose()
            .map_err(|e| e.to_string())?;
        for path in [real.clone(), real.with_file_name("Bowser-Dev")] {
            if (isolated || path == real)
                && path.canonicalize().is_ok_and(|p| {
                    root.starts_with(&p) || web.as_ref().is_some_and(|w| w.starts_with(&p))
                })
            {
                return Err("Refusing to use a browser profile for this launch".into());
            }
        }
    }
    Ok(temporary)
}

struct TemporaryRoot(std::path::PathBuf);

impl Drop for TemporaryRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run(options: LaunchOptions) -> Result<(), String> {
    let _temporary = prepare(&options)?;
    let trace = diagnostics::Log::new(&options)
        .map_err(|e| format!("Cannot create the Linux timing log: {e}"))?;
    let cookies = restore::take().map_err(|e| format!("Cannot open backup data: {e}"))?;
    if cookies.is_none() {
        updates::activate(&options);
    }
    gtk::init().map_err(|e| format!("Cannot open the GTK display. Start Bowser from a graphical session or use xvfb-run. {e}"))?;
    let root = profile::app_data_dir().ok_or("Cannot find the data directory")?;
    if options.agent {
        let addr = agent::parse_loopback_bind(
            options.agent_bind_host.as_deref().unwrap_or("127.0.0.1"),
            options.agent_port.unwrap_or(agent::DEFAULT_PORT),
        )?;
        return agent_host::serve(&root, addr);
    }
    let result = browser::run(&root, options, trace.clone(), cookies);
    trace
        .finish()
        .map_err(|e| format!("Cannot save Linux timing log: {e}"))?;
    result
}
