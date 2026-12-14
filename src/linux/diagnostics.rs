//! Opt-in timing and memory evidence for isolated Linux runs. Only record
//! fixed events, counters and known fixture tokens. Never write page text or URLs.
use crate::{performance::LaunchOptions, tabs::TabId};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    rc::Rc,
    time::Instant,
};
use webkit6::{LoadEvent, WebView, glib, prelude::*};

struct Output {
    start: Instant,
    file: RefCell<File>,
    error: RefCell<Option<io::Error>>,
    detail: bool,
    interaction: bool,
}

#[derive(Clone, Default)]
pub(super) struct Log(Option<Rc<Output>>);

impl Log {
    pub fn new(options: &LaunchOptions) -> io::Result<Self> {
        let Some(path) = options
            .benchmark_log
            .as_ref()
            .or(options.diagnostic_log.as_ref())
        else {
            return Ok(Self::default());
        };
        let start = Instant::now();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        writeln!(
            file,
            "event,elapsed_ms,monotonic_us,tab_id,navigation_id,success,fixture_token,view,pid,private_bytes,count"
        )?;
        let log = Self(Some(Rc::new(Output {
            start,
            file: RefCell::new(file),
            error: RefCell::default(),
            detail: options.diagnostic_detail,
            interaction: options.diagnostic_interaction,
        })));
        log.event("process_start");
        Ok(log)
    }

    fn row(&self, event: &'static str, fields: std::fmt::Arguments<'_>) {
        let Some(output) = &self.0 else { return };
        if output.error.borrow().is_some() {
            return;
        }
        let elapsed = output.start.elapsed().as_secs_f64() * 1000.;
        let tick = glib::monotonic_time();
        if let Err(error) = writeln!(
            output.file.borrow_mut(),
            "{event},{elapsed:.6},{tick},{fields}"
        ) {
            output.error.replace(Some(error));
        }
    }

    pub fn event(&self, event: &'static str) {
        self.row(event, format_args!(",,,,,,,"));
    }

    pub fn detail(&self, count: usize) {
        if !self.0.as_ref().is_some_and(|o| o.detail) {
            return;
        }
        if let Ok(rollup) = fs::read_to_string("/proc/self/smaps_rollup") {
            let size = rollup
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split_ascii_whitespace();
                    matches!(
                        fields.next()?,
                        "Private_Clean:" | "Private_Dirty:" | "Private_Hugetlb:"
                    )
                    .then(|| fields.next()?.parse::<u64>().ok())
                    .flatten()
                })
                .sum::<u64>()
                * 1024;
            self.row(
                "process_memory",
                format_args!(",,,,browser,{},{size},{count}", std::process::id()),
            );
        }
    }

    pub fn interaction(&self, event: &'static str, id: TabId) {
        if self.0.as_ref().is_some_and(|o| o.interaction) {
            self.row(event, format_args!("{},,,,content,,,", id.0));
        }
    }

    pub fn watch(&self, view: &WebView, tab: TabId, fixture: bool) {
        if self.0.is_none() {
            return;
        }
        let log = self.clone();
        let navigation = Rc::new(Cell::new(0u64));
        let failed = Rc::new(Cell::new(false));
        let failure = failed.clone();
        view.connect_load_failed(move |_, _, _, _| {
            failure.set(true);
            false
        });
        let seq = navigation.clone();
        view.connect_load_changed(move |_, event| {
            let id = tab.0;
            match event {
                LoadEvent::Started => {
                    seq.set(seq.get() + 1);
                    failed.set(false);
                    log.row(
                        "navigation_started",
                        format_args!("{id},{},,,,,,", seq.get()),
                    );
                }
                LoadEvent::Finished => {
                    let ok = !failed.get();
                    log.row(
                        "navigation_completed",
                        format_args!("{id},{},{ok},,,,,", seq.get()),
                    );
                    if ok && !fixture {
                        log.event("page_usable");
                    }
                }
                _ => {}
            }
        });
        if fixture {
            let log = self.clone();
            view.connect_title_notify(move |view| {
                let title = view.title().unwrap_or_default();
                if matches!(
                    title.as_str(),
                    "BOWSER_BENCH_READY_LIGHT"
                        | "BOWSER_BENCH_READY_DEMANDING"
                        | "BOWSER_BENCH_READY_TRACKING"
                ) {
                    log.row(
                        "page_usable",
                        format_args!("{},{},true,{title},content,,,", tab.0, navigation.get()),
                    );
                }
            });
        }
    }

    pub fn finish(&self) -> io::Result<()> {
        self.event("process_exit");
        if let Some(log) = &self.0 {
            if let Some(error) = log.error.take() {
                return Err(error);
            }
            log.file.borrow_mut().flush()?;
        }
        Ok(())
    }
}
