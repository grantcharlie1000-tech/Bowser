//! An opt-in agent host. Never shares a WebKit session with a user window.
use super::{engine, storage_dir};
use crate::agent::{self, Command, Op};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::Write,
    net::{SocketAddr, TcpListener},
    path::Path,
    rc::Rc,
    time::Duration,
};
use webkit6::{WebView, gio, glib, prelude::*};

pub fn serve(root: &Path, addr: SocketAddr) -> Result<(), String> {
    let sessions = root.join("agent-sessions");
    storage_dir(&sessions)?;
    let lock = std::fs::File::open(&sessions).map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "An agent already uses this directory")?;
    let listener = TcpListener::bind(addr).map_err(|e| e.to_string())?;
    println!("{}", agent::listening_line(addr));
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    glib::MainContext::default().block_on(async {
        let mut views = HashMap::new();
        loop {
            let socket = listener.try_clone().map_err(|e| e.to_string())?;
            let (mut client, request) = gio::spawn_blocking(move || {
                let (mut stream, peer) = socket.accept()?;
                let timeout = Some(Duration::from_secs(10));
                stream.set_read_timeout(timeout)?;
                stream.set_write_timeout(timeout)?;
                let request = if agent::peer_is_loopback(peer) {
                    agent::read_line(&mut stream, 1_000_000).and_then(|s| agent::parse_command(&s))
                } else {
                    Err("Refused non-loopback connection".into())
                };
                Ok::<_, std::io::Error>((stream, request))
            })
            .await
            .map_err(|_| "Agent input thread failed")?
            .map_err(|e| e.to_string())?;
            let stop = matches!(&request, Ok(Command { op: Op::Stop, .. }));
            let result = match request {
                Ok(_) if stop => Ok(agent::ok_stop()),
                Ok(cmd) => glib::future_with_timeout(
                    Duration::from_secs(45),
                    execute(root, &mut views, cmd),
                )
                .await
                .unwrap_or_else(|_| Err("Agent command timed out".into())),
                Err(error) => Err(error),
            };
            let response = agent::bounded_response(&result.unwrap_or_else(|e| agent::err_json(&e)));
            let _ = gio::spawn_blocking(move || writeln!(client, "{response}")).await;
            if stop {
                return Ok(());
            }
        }
    })
}

struct Session {
    view: WebView,
    failure: Rc<RefCell<Option<String>>>,
}

async fn execute(
    root: &Path,
    views: &mut HashMap<String, Session>,
    cmd: Command,
) -> Result<String, String> {
    if !views.contains_key(&cmd.session) {
        if views.len() >= agent::MAX_SESSIONS {
            return Err("Session limit reached".into());
        }
        let dir = agent::session_dir(root, &cmd.session)?;
        storage_dir(&dir)?;
        let session = engine::session(Some(&dir))?;
        session.connect_download_started(|_, d| d.cancel());
        let view = WebView::builder().network_session(&session).build();
        engine::restrict(&view, None, |_, _, _| {});
        view.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        view.connect_script_dialog(|_, _| true);
        let failure = Rc::new(RefCell::new(None));
        view.connect_load_failed(glib::clone!(
            #[strong]
            failure,
            move |_, _, _, error| {
                failure.replace(Some(error.to_string()));
                true
            }
        ));
        view.connect_web_process_terminated(glib::clone!(
            #[strong]
            failure,
            move |_, _| {
                failure.replace(Some("Page process stopped".into()));
            }
        ));
        views.insert(cmd.session.clone(), Session { view, failure });
    }
    let Session { view, failure } = &views[&cmd.session];
    let script = match &cmd.op {
        Op::Navigate(_) | Op::Back => {
            failure.take();
            if let Op::Navigate(url) = &cmd.op {
                view.load_uri(url);
            } else if view.can_go_back() {
                view.go_back();
            } else {
                return Err("No earlier page".into());
            }
            while view.is_loading() {
                glib::timeout_future(Duration::from_millis(20)).await;
            }
            if let Some(error) = failure.take() {
                return Err(error);
            }
            let uri = view.uri().ok_or("Navigation failed")?;
            agent::navigation_url(&uri)?;
            return Ok(agent::ok_url(&uri));
        }
        Op::Snapshot => agent::snapshot_script().to_owned(),
        Op::Text { .. } => agent::text_script().to_owned(),
        Op::Script(expression) => agent::eval_script(expression),
        Op::Click { refer, selector } => agent::click_script(refer.as_deref(), selector.as_deref()),
        Op::Fill { refer, text } => agent::fill_script(refer, text),
        Op::Press { key } => agent::press_script(key),
        Op::Stop => unreachable!(),
    };
    let result = view
        .evaluate_javascript_future(&script, None, None)
        .await
        .map_err(|e| e.to_string())?;
    let json = result.to_json(0).ok_or("Could not read the page result")?;
    match cmd.op {
        Op::Snapshot => agent::shape_page_json(&json),
        Op::Text { markdown } => agent::text_response(&json, markdown),
        Op::Script(_) => Ok(agent::action_response(&json, false)),
        _ => Ok(agent::action_response(&json, true)),
    }
}
